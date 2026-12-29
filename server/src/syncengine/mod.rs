use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::exifnorm::{
    compute_image_payload_sha1, compute_image_payload_sha1_file, inject_jpeg_exif_lossless,
    normalize_capture_time,
};
use crate::immich::ImmichClient;
use crate::logbuf::{LogBuffer, ServerLogEntry};
use crate::models::{
    AckCleanedRequest, AckCleanedResponse, AckPulledRequest, AckPulledResponse,
    AdminOverviewResponse, AssetOrigin, AssetRecord, AutoBootstrapStatus, BootstrapResponse,
    CheckHashesRequest, CheckHashesResponse, ConfirmDeletesRequest, ConfirmDeletesResponse,
    DeleteDeviceResponse, DeletedCandidate, DeviceAssetRecord, DeviceAssetState, ExifStatus,
    GlobalStatus, HashAliasKind, LinkedItem, ManifestRequest, ManifestResponse, MediaType,
    PayloadIndexStatus, PendingLocalCleanup, PullBatchQuery, PullBatchResponse, PullSummary,
    RestoreRetentionResponse, RetentionListResponse, TrashRetentionResponse, UploadResponse,
    DEFAULT_PAYLOAD_INDEX_CONCURRENCY, MAX_PAYLOAD_INDEX_CONCURRENCY,
};
use crate::store::Store;

mod dedup;

const META_AUTO_BOOTSTRAP_MINS: &str = "auto_bootstrap_interval_mins";

fn detect_heif_converter() -> Option<&'static str> {
    static BIN: OnceLock<Option<&'static str>> = OnceLock::new();
    *BIN.get_or_init(|| {
        for candidate in ["heif-convert", "heif-dec"] {
            if let Ok(out) = std::process::Command::new(candidate)
                .arg("--version")
                .output()
                && out.status.success() {
                    return Some(candidate);
                }
        }
        None
    })
}

#[derive(Clone)]
struct DeletePlan {
    id: String,
    created: std::time::Instant,
    pairs: HashMap<String, String>,
}

pub(crate) struct TimeFixDerivedRow {
    pub row: crate::store::TimeScanAssetRow,
    pub raw_fn_match: Option<crate::exifnorm::FilenameTimeMatch>,
}

pub(crate) struct TimeFixSnapshot {
    pub assets_gen: u64,
    pub default_tz: i32,
    pub built_at: i64,
    pub rows: Vec<TimeFixDerivedRow>,
    pub albums: Vec<String>,
}

impl TimeFixDerivedRow {
    fn filename_tz(row: &crate::store::TimeScanAssetRow, default_tz: i32) -> i32 {
        match (row.exif_status, row.tz_offset_explicit) {
            (ExifStatus::Ok, Some(explicit)) if explicit != 0 => explicit,
            _ => default_tz,
        }
    }
}

fn operation_id(prefix: &str) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    format!(
        "{prefix}-{}-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or_default(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

pub struct SyncEngine {
    delete_plans: Arc<std::sync::Mutex<HashMap<String, DeletePlan>>>,
    manifest_generations: std::sync::Mutex<HashMap<String, u64>>,
    deletion_lock: tokio::sync::Mutex<()>,
    retention_cursor: tokio::sync::Mutex<String>,
    maintenance_lock: Arc<tokio::sync::Mutex<()>>,

    pub config: Config,
    pub store: Arc<Store>,
    pub immich: Arc<ImmichClient>,
    pub payload_index_status: Arc<RwLock<PayloadIndexStatus>>,
    /// Cooperative stop flag for the background payload indexer.
    pub payload_index_cancel: Arc<AtomicBool>,
    pub auto_bootstrap_status: Arc<RwLock<AutoBootstrapStatus>>,
    auto_bootstrap_notify: Arc<tokio::sync::Notify>,
    pub log_buffer: LogBuffer,
    log_mirrored_via_tracing: bool,
    heic_transcode_sem: Arc<tokio::sync::Semaphore>,
    dedup_control: tokio::sync::watch::Sender<dedup::Control>,
    time_fix_control: tokio::sync::watch::Sender<dedup::Control>,
    time_fix_cache: Arc<RwLock<Option<Arc<TimeFixSnapshot>>>>,
    time_fix_build_lock: Arc<tokio::sync::Mutex<()>>,
    time_fix_snapshot_builds: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) dedup_cache: Arc<RwLock<Option<Arc<dedup::DedupScanCache>>>>,
    pub(crate) dedup_job_status: Arc<RwLock<crate::models::DedupJobStatus>>,
    pub(crate) time_fix_bulk_status: Arc<RwLock<crate::models::TimeFixBulkJobStatus>>,
}

impl SyncEngine {
    pub fn new(config: Config, store: Arc<Store>, immich: Arc<ImmichClient>) -> Self {
        Self::with_log_buffer(config, store, immich, LogBuffer::new(300), false)
    }

    pub fn with_log_buffer(
        config: Config,
        store: Arc<Store>,
        immich: Arc<ImmichClient>,
        log_buffer: LogBuffer,
        log_mirrored_via_tracing: bool,
    ) -> Self {
        let initial_interval = store
            .get_meta(META_AUTO_BOOTSTRAP_MINS)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(config.auto_bootstrap_interval_mins);

        let init_summary = if initial_interval > 0 {
            format!("已启用：每 {initial_interval} 分钟自动对账")
        } else {
            "未启用定时自动对账".to_string()
        };

        Self {
            delete_plans: Default::default(),
            manifest_generations: Default::default(),
            deletion_lock: Default::default(),
            retention_cursor: Default::default(),
            maintenance_lock: Default::default(),

            config,
            store,
            immich,
            payload_index_status: Arc::new(RwLock::new(PayloadIndexStatus {
                message: "尚未运行".to_string(),
                concurrency: DEFAULT_PAYLOAD_INDEX_CONCURRENCY,
                ..Default::default()
            })),
            payload_index_cancel: Arc::new(AtomicBool::new(false)),
            auto_bootstrap_status: Arc::new(RwLock::new(AutoBootstrapStatus {
                interval_mins: initial_interval,
                running: false,
                last_run_at: None,
                last_summary: init_summary,
            })),
            auto_bootstrap_notify: Arc::new(tokio::sync::Notify::new()),
            log_buffer,
            log_mirrored_via_tracing,
            heic_transcode_sem: Arc::new(tokio::sync::Semaphore::new(2)),
            dedup_control: tokio::sync::watch::channel(dedup::Control::Run).0,
            time_fix_control: tokio::sync::watch::channel(dedup::Control::Run).0,
            time_fix_cache: Arc::new(RwLock::new(None)),
            time_fix_build_lock: Arc::new(tokio::sync::Mutex::new(())),
            time_fix_snapshot_builds: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            dedup_cache: Arc::new(RwLock::new(None)),
            dedup_job_status: Arc::new(RwLock::new(crate::models::DedupJobStatus::default())),
            time_fix_bulk_status: Arc::new(RwLock::new(
                crate::models::TimeFixBulkJobStatus::default(),
            )),
        }
    }

    pub fn record_info(&self, msg: impl Into<String>) {
        let m = msg.into();
        tracing::info!("{}", m);
        if !self.log_mirrored_via_tracing {
            self.log_buffer.push("INFO", "coordinator", m);
        }
    }

    pub fn record_warn(&self, msg: impl Into<String>) {
        let m = msg.into();
        tracing::warn!("{}", m);
        if !self.log_mirrored_via_tracing {
            self.log_buffer.push("WARN", "coordinator", m);
        }
    }

    pub fn recent_logs(&self, limit: usize) -> Vec<ServerLogEntry> {
        self.log_buffer.recent(limit)
    }

    pub fn heic_transcode_available(&self) -> bool {
        detect_heif_converter().is_some()
    }

    pub async fn bootstrap_from_immich(&self) -> AppResult<BootstrapResponse> {
        let _guard = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let now = Utc::now().timestamp();
        let (summaries, albums_complete) = self.immich.fetch_all_timeline_assets().await?;
        let mut active_count = 0usize;
        let mut archived_count = 0usize;

        let records: Vec<AssetRecord> = summaries
            .into_iter()
            .map(|s| {
                match s.global_status {
                    GlobalStatus::Active => active_count += 1,
                    GlobalStatus::ArchivedRetention => archived_count += 1,
                    GlobalStatus::Trashed | GlobalStatus::DeletedPermanent => {}
                }
                AssetRecord {
                    immich_asset_id: s.id,
                    raw_sha1: s.raw_sha1,
                    media_type: s.media_type,
                    mime_type: s.mime_type,
                    original_filename: s.original_filename,
                    file_size: s.file_size,
                    canonical_taken_at: s.taken_at,
                    tz_offset_seconds: s.tz_offset_seconds,
                    exif_status: s.exif_status,
                    global_status: s.global_status,
                    live_photo_video_id: s.live_photo_video_id,
                    album_name: s.album_name,
                    updated_at: now,
                }
            })
            .collect();

        let store = self.store.clone();
        let _retention = self.retention_cursor.lock().await;
        let (mut records, missing) = tokio::task::spawn_blocking(move || {
            let missing = store.missing_before_import(&records, now)?;
            Ok::<_, AppError>((records, missing))
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        if records.is_empty() && !missing.is_empty() {
            return Err(AppError::Conflict("远端清单为空，保留现有索引".into()));
        }
        for id in missing {
            if let Some(remote) = self.immich.get_asset_info(&id).await? {
                if remote.id != id || remote.global_status != GlobalStatus::Trashed {
                    return Err(AppError::Conflict(
                        "远端清单遗漏仍存在的资产，已停止对账".into(),
                    ));
                }
                if let Some(mut row) = self.store.get_asset(&id)? {
                    row.global_status = GlobalStatus::Trashed;
                    row.updated_at = now;
                    records.push(row);
                }
            }
        }
        let store = self.store.clone();
        let (imported, pruned) = tokio::task::spawn_blocking(move || {
            store.upsert_assets_batch_inner(&records, albums_complete, Some(now))
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        self.record_info(format!(
            "引导导入完成：更新 {imported} 项（活跃 {active_count} / 留存 {archived_count} / 清理幽灵 {pruned}）"
        ));

        Ok(BootstrapResponse {
            imported_or_updated: imported,
            active_count,
            archived_count,
            pruned_count: pruned,
        })
    }

    /// Phase 1 of retention reconciliation (lock-free network I/O):
    /// Reads up to 32 retention/trashed assets under `retention_cursor`, releases the cursor lock,
    /// and probes Immich with bounded concurrency (8) without holding `deletion_lock`.
    async fn probe_retention_page(
        &self,
    ) -> AppResult<(Vec<(String, GlobalStatus, i64, GlobalStatus)>, bool)> {
        const RETENTION_PAGE_LIMIT: usize = 256;
        let (archived_rows, has_more) = {
            let mut cursor = self.retention_cursor.lock().await;
            let after = cursor.clone();
            let store = self.store.clone();
            let rows = tokio::task::spawn_blocking(move || {
                store.retention_page_with_status_limit(&after, RETENTION_PAGE_LIMIT)
            })
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
            let has_more = rows.len() == RETENTION_PAGE_LIMIT;
            *cursor = if has_more {
                rows.last().map(|(id, _, _)| id.clone()).unwrap_or_default()
            } else {
                String::new()
            };
            (rows, has_more)
        };

        if archived_rows.is_empty() {
            return Ok((Vec::new(), false));
        }

        let sem = Arc::new(tokio::sync::Semaphore::new(8));
        let mut handles = Vec::with_capacity(archived_rows.len());
        for (id, prev_status, prev_updated_at) in archived_rows {
            let sem = sem.clone();
            let immich = self.immich.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.ok()?;
                match immich.get_asset_info(&id).await {
                    Ok(None) => Some((id, prev_status, prev_updated_at, GlobalStatus::DeletedPermanent)),
                    Ok(Some(info)) => match info.global_status {
                        GlobalStatus::Active => Some((id, prev_status, prev_updated_at, GlobalStatus::Active)),
                        gs @ (GlobalStatus::Trashed | GlobalStatus::DeletedPermanent)
                            if gs != prev_status =>
                        {
                            Some((id, prev_status, prev_updated_at, gs))
                        }
                        GlobalStatus::ArchivedRetention
                        | GlobalStatus::Trashed
                        | GlobalStatus::DeletedPermanent => None,
                    },
                    Err(e) => {
                        tracing::warn!(
                            "reconcile_retention_status skipped asset {} due to transient Immich error: {}",
                            id,
                            e
                        );
                        None
                    }
                }
            }));
        }

        let mut transitions = Vec::new();
        for h in handles {
            if let Ok(Some(item)) = h.await {
                transitions.push(item);
            }
        }
        Ok((transitions, has_more))
    }

    /// Phase 2 of retention reconciliation (local SQLite only):
    /// Applies conditional status updates (`WHERE global_status = expected_prev AND updated_at = expected_ts`)
    /// so stale probes can never overwrite concurrent state changes, and returns the exact count restored to ACTIVE.
    async fn commit_retention_probe(
        &self,
        transitions: Vec<(String, GlobalStatus, i64, GlobalStatus)>,
    ) -> AppResult<usize> {
        if transitions.is_empty() {
            return Ok(0);
        }

        let mut restored = Vec::new();
        let mut deleted = Vec::new();
        let mut trashed = Vec::new();
        for (id, prev, prev_ts, target) in transitions {
            match target {
                GlobalStatus::Active => restored.push((id, prev, prev_ts)),
                GlobalStatus::DeletedPermanent => deleted.push((id, prev, prev_ts)),
                GlobalStatus::Trashed => trashed.push((id, prev, prev_ts)),
                GlobalStatus::ArchivedRetention => {}
            }
        }

        let store = self.store.clone();
        let restored_count = tokio::task::spawn_blocking(move || -> AppResult<usize> {
            let r = store.set_global_status_from_batch(&restored, GlobalStatus::Active)?;
            store.set_global_status_from_batch(&trashed, GlobalStatus::Trashed)?;
            store.set_global_status_from_batch(&deleted, GlobalStatus::DeletedPermanent)?;
            Ok(r)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(restored_count)
    }

    /// Reconcile assets previously moved to retention:
    /// - If user unarchived them in Immich Web -> transition back to ACTIVE
    /// - If user permanently emptied trash in Immich Web -> transition to DELETED_PERMANENT
    ///
    /// Runs remote Immich lookups without holding `deletion_lock`, then commits conditional
    /// transitions to SQLite so concurrent updates are never clobbered.
    pub async fn reconcile_retention_status(&self) -> AppResult<usize> {
        Ok(self.reconcile_retention_status_with_more().await?.0)
    }

    async fn reconcile_retention_status_with_more(&self) -> AppResult<(usize, bool)> {
        let (transitions, has_more) = self.probe_retention_page().await?;
        if transitions.is_empty() {
            return Ok((0, has_more));
        }
        let _guard = self.deletion_lock.lock().await;
        Ok((self.commit_retention_probe(transitions).await?, has_more))
    }

    /// Core 100k-scale manifest diff with deletion circuit breaker.
    pub async fn process_manifest(&self, req: ManifestRequest) -> AppResult<ManifestResponse> {
        let device_id = req.device_id.clone();
        let store_check = self.store.clone();
        let exists = tokio::task::spawn_blocking({
            let did = device_id.clone();
            move || store_check.get_device(&did)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        if exists.is_none() {
            return Err(AppError::NotFound(format!(
                "device '{}' is not registered; call POST /api/v1/devices/register first",
                device_id
            )));
        }

        // Advance per-device manifest generation and invalidate any stale delete plan
        // BEFORE probing Immich so a concurrent confirm_deletes cannot execute an outdated
        // plan, and an older overlapping manifest cannot later overwrite a newer plan.
        let my_gen = {
            let _guard = self.deletion_lock.lock().await;
            self.delete_plans
                .lock()
                .map_err(|_| AppError::Internal("plan lock".into()))?
                .remove(&req.device_id);
            let mut gens = self
                .manifest_generations
                .lock()
                .map_err(|_| AppError::Internal("manifest generation lock".into()))?;
            let entry = gens.entry(req.device_id.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };

        // Phase 1: probe Immich outside `deletion_lock` so remote latency never stalls
        // concurrent delete confirmations or other devices' manifest diffs.
        let (retention_transitions, _) = self.probe_retention_page().await?;

        let _guard = self.deletion_lock.lock().await;
        // Phase 2: commit guarded transitions inside `deletion_lock` before checking generation / diff.
        let restored_count = self.commit_retention_probe(retention_transitions).await?;

        let latest_gen = self
            .manifest_generations
            .lock()
            .map_err(|_| AppError::Internal("manifest generation lock".into()))?
            .get(&req.device_id)
            .copied()
            .unwrap_or(0);
        if latest_gen != my_gen {
            return Err(AppError::Conflict(
                "superseded by a newer manifest for this device".to_string(),
            ));
        }

        let plans = self.delete_plans.clone();
        plans
            .lock()
            .map_err(|_| AppError::Internal("plan lock".into()))?
            .remove(&req.device_id);

        let store = self.store.clone();
        let cb_abs = self.config.delete_circuit_breaker_abs;
        let cb_ratio = self.config.delete_circuit_breaker_ratio;

        tokio::task::spawn_blocking(move || {
            let present_rows = store.list_device_present_assets(&req.device_id)?;
            let total_known_present = present_rows.len();

            // Build lookup maps for O(1) 100k diff
            let mut present_map: HashMap<String, _> = HashMap::with_capacity(total_known_present);
            for row in present_rows {
                present_map.insert(row.local_id.clone(), row);
            }

            let mut need_hash_local_ids = Vec::new();
            let mut pending_local_cleanup = Vec::new();

            let mut still_present = std::collections::HashSet::new();
            for item in &req.items {
                match present_map.remove(&item.local_id) {
                    None => {
                        need_hash_local_ids.push(item.local_id.clone());
                    }
                    Some(known) => {
                        still_present.insert(known.immich_asset_id.clone());
                        // MediaStore can reuse local IDs. Never offer a changed file for cleanup.
                        if known.file_size != item.file_size || known.modified_at != item.modified_at {
                            need_hash_local_ids.push(item.local_id.clone());
                            continue;
                        }
                        match known.global_status {
                            GlobalStatus::Trashed => continue,
                            GlobalStatus::ArchivedRetention | GlobalStatus::DeletedPermanent => {
                                // Already archived/deleted by another device -> never re-upload;
                                // instruct this device to optionally clean its local copy.
                                pending_local_cleanup.push(PendingLocalCleanup {
                                    local_id: known.local_id,
                                    immich_asset_id: known.immich_asset_id,
                                    original_filename: known.original_filename,
                                });
                            }
                            GlobalStatus::Active => {}
                        }
                    }
                }
            }

            // Remaining entries in present_map are files that used to exist on this device
            // and are no longer in the gallery -> deletion candidates (only for ACTIVE assets).
            let mut deleted_candidates: Vec<DeletedCandidate> = present_map
                .into_values()
                .filter(|row| req.scan_complete && row.global_status == GlobalStatus::Active
                    && !still_present.contains(&row.immich_asset_id))
                .map(|row| DeletedCandidate {
                    local_id: row.local_id,
                    immich_asset_id: row.immich_asset_id,
                    original_filename: row.original_filename,
                    canonical_taken_at: row.canonical_taken_at,
                })
                .collect();
            deleted_candidates.sort_by_key(|c| c.canonical_taken_at);

            let del_count = deleted_candidates.len();
            let ratio = if total_known_present > 0 {
                del_count as f64 / total_known_present as f64
            } else {
                0.0
            };

            let (requires_delete_confirm, delete_confirm_reason) = if del_count == 0 {
                (false, None)
            } else if req.items.is_empty() && total_known_present > 0 {
                (
                    true,
                    Some(format!(
                        "Manifest is empty while {} synced assets were previously present (possible gallery permission revocation)",
                        total_known_present
                    )),
                )
            } else if del_count > cb_abs || ratio > cb_ratio {
                (
                    true,
                    Some(format!(
                        "Detected {} local deletions ({:.1}% of {} known assets), exceeding safety threshold (>{} or >{:.0}%)",
                        del_count,
                        ratio * 100.0,
                        total_known_present,
                        cb_abs,
                        cb_ratio * 100.0
                    )),
                )
            } else {
                (false, None)
            };

            let (missing_count, missing_total_bytes) =
                store.compute_missing_pull_summary(&req.device_id)?;
            let missing_albums = store.compute_missing_pull_albums(&req.device_id)?;
            let storage_sufficient = req
                .available_storage_bytes
                .map(|avail| avail >= missing_total_bytes)
                .unwrap_or(true);

            store.touch_device_sync(&req.device_id)?;

            let manifest_id = if del_count > 0 {
                let id = operation_id("manifest");
                let plan = DeletePlan {
                    id: id.clone(), created: std::time::Instant::now(),
                    pairs: deleted_candidates.iter().map(|c| (c.local_id.clone(), c.immich_asset_id.clone())).collect(),
                };
                plans.lock().map_err(|_| AppError::Internal("plan lock".into()))?.insert(req.device_id.clone(), plan);
                Some(id)
            } else { None };
            Ok(ManifestResponse {
                manifest_id,
                need_hash_local_ids,
                deleted_candidates,
                requires_delete_confirm,
                delete_confirm_reason,
                pending_local_cleanup,
                pull_summary: PullSummary {
                    missing_count,
                    missing_total_bytes,
                    storage_sufficient,
                    albums: missing_albums,
                },
                restored_from_retention_count: restored_count,
            })
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))?
    }

    pub async fn confirm_deletes(
        &self,
        req: ConfirmDeletesRequest,
    ) -> AppResult<ConfirmDeletesResponse> {
        let _guard = self.deletion_lock.lock().await;
        let _maintenance = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中，请稍后重试".into()))?;
        let stale = || AppError::Conflict("删除预览已失效或设备映射改变，请重新扫描".into());
        let plan = {
            let plans = self.delete_plans.lock().map_err(|_| stale())?;
            let plan = plans.get(&req.device_id).ok_or_else(stale)?;
            if Some(&plan.id) != req.manifest_id.as_ref()
                || plan.created.elapsed() > Duration::from_secs(900)
            {
                return Err(stale());
            }
            plan.clone()
        };
        let plan_id = plan.id.clone();
        let store = self.store.clone();
        let did = req.device_id.clone();
        let lids = req.local_ids;
        let pairs = tokio::task::spawn_blocking(move || {
            let pairs = store.resolve_device_local_ids_to_assets(&did, &lids)?;
            let selected: std::collections::HashSet<_> = lids.iter().collect();
            if selected.len() != plan.pairs.len()
                || pairs.len() != lids.len()
                || lids.len() != selected.len()
                || pairs
                    .iter()
                    .any(|(lid, aid)| plan.pairs.get(lid) != Some(aid))
            {
                return Err(stale());
            }
            let targets: std::collections::HashSet<_> = plan.pairs.values().collect();
            if store.list_device_present_assets(&did)?.iter().any(|row| {
                targets.contains(&row.immich_asset_id)
                    && (row.global_status != GlobalStatus::Active
                        || !selected.contains(&row.local_id))
            }) {
                return Err(stale());
            }
            Ok(pairs)
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        let mut asset_ids: Vec<_> = pairs.iter().map(|(_, aid)| aid.clone()).collect();
        asset_ids.sort();
        asset_ids.dedup();
        let album_id = self.immich.archive_and_add_to_retention(&asset_ids).await?;

        let store = self.store.clone();
        let did = req.device_id.clone();
        let archived_count = tokio::task::spawn_blocking(move || {
            store.mark_confirmed_deletes(&did, &pairs)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        if let Ok(mut plans) = self.delete_plans.lock()
            && plans.get(&req.device_id).is_some_and(|p| p.id == plan_id)
        {
            plans.remove(&req.device_id);
        }

        Ok(ConfirmDeletesResponse {
            archived_count,
            retention_album_id: album_id,
        })
    }

    pub async fn check_hashes(&self, req: CheckHashesRequest) -> AppResult<CheckHashesResponse> {
        use futures_util::stream::{self, StreamExt};

        let now = Utc::now().timestamp();
        if req.items.is_empty() {
            return Ok(CheckHashesResponse {
                linked: Vec::new(),
                missing_local_ids: Vec::new(),
            });
        }

        // 1. Single batched read-only lookup across all items in one SQLite read connection.
        let normalized: Vec<(crate::models::HashCheckItem, String, Option<String>)> = req
            .items
            .into_iter()
            .map(|item| {
                let norm_sha1 = item.sha1.trim().to_lowercase();
                let norm_payload = item
                    .payload_sha1
                    .as_deref()
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty());
                (item, norm_sha1, norm_payload)
            })
            .collect();

        let queries: Vec<(String, Option<String>)> = normalized
            .iter()
            .map(|(_, sha, pay)| (sha.clone(), pay.clone()))
            .collect();
        let store = self.store.clone();
        let local_hits = tokio::task::spawn_blocking(move || store.lookup_assets_by_hashes_batch(&queries))
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let mut linked = Vec::new();
        let mut device_recs_to_upsert = Vec::new();
        let mut unresolved = Vec::new();

        for ((item, norm_sha1, _), hit) in normalized.into_iter().zip(local_hits) {
            if let Some((immich_asset_id, global_status)) = hit {
                device_recs_to_upsert.push(DeviceAssetRecord {
                    device_id: req.device_id.clone(),
                    local_id: item.local_id.clone(),
                    immich_asset_id: immich_asset_id.clone(),
                    local_sha1: norm_sha1,
                    file_size: item.file_size,
                    modified_at: item.modified_at,
                    origin: AssetOrigin::Linked,
                    state: DeviceAssetState::Present,
                    last_seen_at: now,
                });
                linked.push(LinkedItem {
                    local_id: item.local_id,
                    immich_asset_id,
                    global_status,
                });
            } else {
                unresolved.push((item, norm_sha1));
            }
        }

        let mut missing_local_ids = Vec::new();
        let mut assets_to_upsert = Vec::new();

        if !unresolved.is_empty() {
            // 2. Ask Immich bulk-upload-check for remaining hashes.
            let check_pairs: Vec<(String, String)> = unresolved
                .iter()
                .map(|(it, sha)| (it.local_id.clone(), sha.clone()))
                .collect();
            let matches = self.immich.bulk_upload_check(&check_pairs).await?;
            let match_map: HashMap<String, String> = matches
                .into_iter()
                .map(|m| (m.local_id, m.immich_asset_id))
                .collect();

            let matched_asset_ids: Vec<String> = match_map.values().cloned().collect();
            let store = self.store.clone();
            let existing_map =
                tokio::task::spawn_blocking(move || store.get_assets_batch(&matched_asset_ids))
                    .await
                    .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

            // Fetch metadata from Immich concurrently (8-way) only for matched assets not yet enriched locally.
            let mut need_enrich_ids: Vec<String> = Vec::new();
            let mut seen_enrich = std::collections::HashSet::new();
            for aid in match_map.values() {
                let needs_enrich = existing_map
                    .get(aid)
                    .map(|a| a.raw_sha1.is_empty() || a.file_size <= 0)
                    .unwrap_or(true);
                if needs_enrich && seen_enrich.insert(aid.clone()) {
                    need_enrich_ids.push(aid.clone());
                }
            }

            let enrich_futs: Vec<_> = need_enrich_ids
                .into_iter()
                .map(|aid| async move {
                    let info = self.immich.get_asset_info(&aid).await?;
                    Ok::<_, AppError>((aid, info))
                })
                .collect();
            let enriched_list: Vec<(String, Option<crate::immich::ImmichAssetSummary>)> =
                stream::iter(enrich_futs)
                    .buffer_unordered(8)
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect::<AppResult<Vec<_>>>()?;
            let enriched_map: HashMap<String, Option<crate::immich::ImmichAssetSummary>> =
                enriched_list.into_iter().collect();

            let mut queued_asset_ids = std::collections::HashSet::new();
            for (item, norm_sha1) in unresolved {
                if let Some(immich_asset_id) = match_map.get(&item.local_id) {
                    let global_status = if let Some(existing) = existing_map.get(immich_asset_id)
                        && !existing.raw_sha1.is_empty()
                        && existing.file_size > 0
                    {
                        existing.global_status
                    } else if let Some(Some(info)) = enriched_map.get(immich_asset_id) {
                        let gs = info.global_status;
                        if queued_asset_ids.insert(info.id.clone()) {
                            assets_to_upsert.push(AssetRecord {
                                immich_asset_id: info.id.clone(),
                                raw_sha1: if info.raw_sha1.is_empty() {
                                    norm_sha1.clone()
                                } else {
                                    info.raw_sha1.clone()
                                },
                                media_type: info.media_type,
                                mime_type: info.mime_type.clone(),
                                original_filename: info.original_filename.clone(),
                                file_size: if info.file_size > 0 {
                                    info.file_size
                                } else {
                                    item.file_size
                                },
                                canonical_taken_at: info.taken_at,
                                tz_offset_seconds: info.tz_offset_seconds,
                                exif_status: info.exif_status,
                                global_status: info.global_status,
                                live_photo_video_id: info.live_photo_video_id.clone(),
                                album_name: info.album_name.clone(),
                                updated_at: now,
                            });
                        }
                        gs
                    } else {
                        missing_local_ids.push(item.local_id);
                        continue;
                    };

                    if matches!(
                        global_status,
                        GlobalStatus::Trashed | GlobalStatus::DeletedPermanent
                    ) {
                        missing_local_ids.push(item.local_id);
                        continue;
                    }

                    device_recs_to_upsert.push(DeviceAssetRecord {
                        device_id: req.device_id.clone(),
                        local_id: item.local_id.clone(),
                        immich_asset_id: immich_asset_id.clone(),
                        local_sha1: norm_sha1,
                        file_size: item.file_size,
                        modified_at: item.modified_at,
                        origin: AssetOrigin::Linked,
                        state: DeviceAssetState::Present,
                        last_seen_at: now,
                    });
                    linked.push(LinkedItem {
                        local_id: item.local_id,
                        immich_asset_id: immich_asset_id.clone(),
                        global_status,
                    });
                } else {
                    missing_local_ids.push(item.local_id);
                }
            }
        }

        // 3. Commit all newly enriched assets & device links in batched SQLite transactions.
        if !assets_to_upsert.is_empty() || !device_recs_to_upsert.is_empty() {
            let store = self.store.clone();
            tokio::task::spawn_blocking(move || -> AppResult<()> {
                if !assets_to_upsert.is_empty() {
                    store.upsert_assets_batch(&assets_to_upsert)?;
                }
                if !device_recs_to_upsert.is_empty() {
                    store.upsert_device_assets_batch(&device_recs_to_upsert)?;
                }
                Ok(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;
        }

        Ok(CheckHashesResponse {
            linked,
            missing_local_ids,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ingest_uploaded_file(
        &self,
        device_id: String,
        local_id: String,
        original_filename: String,
        mime_type: String,
        media_type: MediaType,
        device_taken_at: i64,
        device_modified_at: i64,
        file_size: i64,
        raw_sha1: String,
        album_name: Option<String>,
        temp_file_path: &Path,
        live_video_path: Option<(&Path, bool)>,
    ) -> AppResult<UploadResponse> {
        let now = Utc::now().timestamp();
        let norm_sha1 = raw_sha1.to_lowercase();
        let clean_album = album_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let payload_sha1 = if media_type == MediaType::Image {
            let _permit = self.media_slot().await?;
            let source = temp_file_path.to_owned();
            tokio::task::spawn_blocking(move || compute_image_payload_sha1_file(&source))
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?
        } else {
            None
        };

        // Check hash aliases first (RAW, EXIF_PATCHED, and metadata-stripped IMAGE_PAYLOAD)
        let alias_hit = {
            let store = self.store.clone();
            let sha = norm_sha1.clone();
            let psha = if live_video_path.is_none() {
                payload_sha1.clone()
            } else {
                None
            };
            tokio::task::spawn_blocking(move || -> AppResult<Option<(String, GlobalStatus)>> {
                if let Some((aid, gs)) = store.lookup_asset_by_sha1(&sha)?
                    && matches!(gs, GlobalStatus::Active | GlobalStatus::ArchivedRetention)
                {
                    return Ok(Some((aid, gs)));
                }
                if let Some(ref p) = psha
                    && let Some(live) = store.lookup_active_or_archived_by_payload_sha1(p)? {
                        return Ok(Some(live));
                    }
                Ok(None)
            })
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??
        };

        if let Some((existing_id, _status)) = alias_hit {
            let existing = {
                let store = self.store.clone();
                let id_clone = existing_id.clone();
                tokio::task::spawn_blocking(move || store.get_asset(&id_clone))
                    .await
                    .map_err(|e| AppError::Internal(format!("join error: {e}")))??
            };

            if let Some((video, _)) = live_video_path {
                use sha1::{Digest, Sha1};
                use tokio::io::AsyncReadExt;
                let remote = self
                    .immich
                    .get_asset_info(&existing_id)
                    .await?
                    .filter(|a| a.raw_sha1 == norm_sha1 && a.global_status == GlobalStatus::Active)
                    .and_then(|a| a.live_photo_video_id)
                    .ok_or_else(|| {
                        AppError::Conflict("静态图已存在，实况关系缺失，未标记备份成功".into())
                    })?;
                let mut input = tokio::fs::File::open(video).await?;
                let mut buf = vec![0; 128 * 1024];
                let mut hash = Sha1::new();
                loop {
                    let n = input.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
                let digest = hex::encode(hash.finalize());
                if !self.immich.get_asset_info(&remote).await?.is_some_and(|v| {
                    v.global_status == GlobalStatus::Active && v.raw_sha1 == digest
                }) || existing
                    .as_ref()
                    .and_then(|r| r.live_photo_video_id.as_ref())
                    != Some(&remote)
                {
                    return Err(AppError::Conflict("实况视频有冲突，未标记备份成功".into()));
                }
            }
            let rec = DeviceAssetRecord {
                device_id,
                local_id,
                immich_asset_id: existing_id.clone(),
                local_sha1: norm_sha1.clone(),
                file_size,
                modified_at: device_modified_at,
                origin: AssetOrigin::Linked,
                state: DeviceAssetState::Present,
                last_seen_at: now,
            };
            let store = self.store.clone();
            tokio::task::spawn_blocking(move || store.upsert_device_asset(&rec))
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

            let (taken_at, explicit_tz, exif_status, live_vid) = existing
                .map(|a| {
                    (
                        a.canonical_taken_at,
                        a.tz_offset_seconds,
                        a.exif_status,
                        a.live_photo_video_id,
                    )
                })
                .unwrap_or((device_taken_at, None, ExifStatus::Ok, None));

            return Ok(UploadResponse {
                immich_asset_id: existing_id,
                raw_sha1: norm_sha1,
                canonical_taken_at: taken_at,
                tz_offset_seconds: explicit_tz.unwrap_or(self.config.default_tz_offset_seconds),
                explicit_tz_offset_seconds: explicit_tz,
                exif_status,
                duplicate: true,
                live_photo_video_id: live_vid,
            });
        }

        // Normalize capture timestamp before forwarding to Immich
        let norm_time = normalize_capture_time(
            temp_file_path,
            &original_filename,
            media_type,
            device_taken_at,
            device_modified_at,
            None,
            self.config.default_tz_offset_seconds,
        );

        let created_dt = DateTime::<Utc>::from_timestamp(norm_time.canonical_taken_at, 0)
            .unwrap_or_else(Utc::now);
        let modified_dt =
            DateTime::<Utc>::from_timestamp(device_modified_at, 0).unwrap_or(created_dt);

        let device_asset_id = format!("{}-{}", device_id, local_id);

        // If client attached a companion live/moving photo MP4 (e.g. HarmonyOS MOVING_PHOTO),
        // upload the companion video to Immich first so the still image links to it via livePhotoVideoId.
        let mut uploaded_live_video_id: Option<String> = None;
        if media_type == MediaType::Image
            && let Some((lv_path, quicktime)) = live_video_path
        {
            let stem = std::path::Path::new(&original_filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("live_photo");
            let video_filename = if quicktime {
                format!("{stem}.mov")
            } else {
                format!("{stem}.mp4")
            };
            let video_device_asset_id = format!("{device_asset_id}:live");
            match self
                .immich
                .upload_asset_file(
                    lv_path,
                    &video_filename,
                    if quicktime {
                        "video/quicktime"
                    } else {
                        "video/mp4"
                    },
                    &device_id,
                    &video_device_asset_id,
                    created_dt,
                    modified_dt,
                    None,
                )
                .await
            {
                Ok(vid_out) => {
                    uploaded_live_video_id = Some(vid_out.id);
                }
                Err(e) => return Err(e),
            }
        }

        let outcome = self
            .immich
            .upload_asset_file(
                temp_file_path,
                &original_filename,
                &mime_type,
                &device_id,
                &device_asset_id,
                created_dt,
                modified_dt,
                uploaded_live_video_id.as_deref(),
            )
            .await?;

        if let Some(expected) = &uploaded_live_video_id {
            let confirmed = self.immich.get_asset_info(&outcome.id).await?;
            if confirmed.and_then(|a| a.live_photo_video_id).as_ref() != Some(expected) {
                return Err(AppError::Conflict("实况视频关联未确认，请重试".into()));
            }
        }
        if let Some(ref album) = clean_album
            && let Err(e) = self.immich.ensure_album_and_add_asset(album, &outcome.id).await
        {
            tracing::warn!(
                "failed to add uploaded asset {} to Immich album '{}': {}",
                outcome.id,
                album,
                e
            );
        }

        let actual_global_status = if outcome.duplicate {
            // Never blindly assume a duplicate hit is ACTIVE — Immich may have matched a TRASHED asset.
            let info = self
                .immich
                .get_asset_info(&outcome.id)
                .await?
                .ok_or_else(|| {
                    AppError::Conflict(format!("重复命中的 Immich 资产 {} 不存在", outcome.id))
                })?;
            info.global_status
        } else {
            GlobalStatus::Active
        };

        let asset_rec = AssetRecord {
            immich_asset_id: outcome.id.clone(),
            raw_sha1: norm_sha1.clone(),
            media_type,
            mime_type,
            original_filename,
            file_size,
            canonical_taken_at: norm_time.canonical_taken_at,
            tz_offset_seconds: norm_time.tz_offset_seconds,
            exif_status: norm_time.exif_status,
            global_status: actual_global_status,
            live_photo_video_id: uploaded_live_video_id.clone(),
            album_name: clean_album,
            updated_at: now,
        };

        let dev_rec = DeviceAssetRecord {
            device_id,
            local_id,
            immich_asset_id: outcome.id.clone(),
            local_sha1: norm_sha1.clone(),
            file_size,
            modified_at: device_modified_at,
            origin: AssetOrigin::LocalCapture,
            state: DeviceAssetState::Present,
            last_seen_at: now,
        };

        let store = self.store.clone();
        let asset_id_for_alias = outcome.id.clone();
        let psha_for_alias = payload_sha1;
        tokio::task::spawn_blocking(move || -> AppResult<()> {
            store.upsert_asset(&asset_rec)?;
            store.upsert_device_asset(&dev_rec)?;
            if let Some(ref psha) = psha_for_alias {
                store.upsert_hash_alias(psha, &asset_id_for_alias, HashAliasKind::ImagePayload, now)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(UploadResponse {
            immich_asset_id: outcome.id,
            raw_sha1: norm_sha1,
            canonical_taken_at: norm_time.canonical_taken_at,
            tz_offset_seconds: norm_time
                .tz_offset_seconds
                .unwrap_or(self.config.default_tz_offset_seconds),
            explicit_tz_offset_seconds: norm_time.tz_offset_seconds,
            exif_status: norm_time.exif_status,
            duplicate: outcome.duplicate,
            live_photo_video_id: uploaded_live_video_id,
        })
    }

    pub async fn pull_batch(&self, query: PullBatchQuery) -> AppResult<PullBatchResponse> {
        let store = self.store.clone();
        let default_tz = self.config.default_tz_offset_seconds;
        let limit = query.limit.unwrap_or(200).clamp(1, 1000);
        let albums_filter: Option<Vec<Option<String>>> = match query.albums_json {
            Some(ref raw) if !raw.trim().is_empty() => {
                let parsed: Vec<Option<String>> = serde_json::from_str(raw).map_err(|e| {
                    AppError::BadRequest(format!("invalid albums_json parameter: {e}"))
                })?;
                Some(parsed)
            }
            _ => None,
        };

        let descending = query
            .order
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("DESC"))
            .unwrap_or(false);

        tokio::task::spawn_blocking(move || {
            let dev = store.get_device(&query.device_id)?.ok_or_else(|| {
                AppError::NotFound(format!("device '{}' not registered", query.device_id))
            })?;

            let explicit_cursor = query.cursor_taken_at.map(|ts| {
                let aid = query.cursor_asset_id.clone().unwrap_or_default();
                (ts, aid)
            });

            let (items, has_more) = store.query_pull_batch(
                &query.device_id,
                explicit_cursor
                    .as_ref()
                    .map(|(ts, aid)| (*ts, aid.as_str())),
                albums_filter.as_deref(),
                descending,
                limit,
                default_tz,
            )?;

            let fallback_cursor = (
                query.cursor_taken_at.unwrap_or(dev.last_pull_taken_at),
                query.cursor_asset_id.unwrap_or(dev.last_pull_asset_id),
            );
            let (next_ts, next_aid) = items
                .last()
                .map(|it| (it.canonical_taken_at, it.immich_asset_id.clone()))
                .unwrap_or(fallback_cursor);

            Ok(PullBatchResponse {
                items,
                next_cursor_taken_at: next_ts,
                next_cursor_asset_id: next_aid,
                has_more,
            })
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))?
    }

    pub async fn ack_pulled(&self, req: AckPulledRequest) -> AppResult<AckPulledResponse> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let (acknowledged, last_pull_taken_at, last_pull_asset_id) = store.ack_pulled_batch(
                &req.device_id,
                &req.items,
                req.cursor_taken_at,
                req.cursor_asset_id.as_deref(),
            )?;
            Ok(AckPulledResponse {
                acknowledged,
                last_pull_taken_at,
                last_pull_asset_id,
            })
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))?
    }

    pub async fn ack_cleaned(&self, req: AckCleanedRequest) -> AppResult<AckCleanedResponse> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let cleaned = store.mark_cleaned_local_ids(&req.device_id, &req.local_ids)?;
            Ok(AckCleanedResponse { cleaned })
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))?
    }

    // --- Web Admin Dashboard & Background Payload Hash Indexer ---

    pub fn get_payload_index_status(&self) -> PayloadIndexStatus {
        self.payload_index_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub async fn get_admin_overview(&self) -> AppResult<AdminOverviewResponse> {
        let store = self.store.clone();
        let (stats, devices) = tokio::task::spawn_blocking(move || {
            let stats = store.get_admin_asset_stats()?;
            let devices = store.list_admin_devices()?;
            Ok::<_, AppError>((stats, devices))
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let (immich_reachable, immich_version, retention_album_id) =
            match self.immich.detect_server_info().await {
                Ok(info) => {
                    let aid = self.immich.ensure_retention_album().await.ok();
                    (true, Some(info.version), aid)
                }
                Err(_) => (false, None, self.immich.cached_retention_album_id()),
            };

        Ok(AdminOverviewResponse {
            separate_admin: self.config.admin_token.is_some(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            immich_base_url: self.config.immich_base_url.clone(),
            immich_reachable,
            immich_version,
            retention_album_name: self.config.retention_album_name.clone(),
            retention_album_id,
            stats,
            devices,
            payload_index: self.get_payload_index_status(),
            auto_bootstrap: self.get_auto_bootstrap_status(),
            heic_transcode_available: self.heic_transcode_available(),
        })
    }

    pub fn get_auto_bootstrap_status(&self) -> AutoBootstrapStatus {
        self.auto_bootstrap_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub async fn set_auto_bootstrap_interval(
        &self,
        interval_mins: u64,
    ) -> AppResult<AutoBootstrapStatus> {
        let clean = if interval_mins == 0 {
            0
        } else {
            interval_mins.clamp(5, 10080)
        };
        let store = self.store.clone();
        let val_str = clean.to_string();
        tokio::task::spawn_blocking(move || store.set_meta(META_AUTO_BOOTSTRAP_MINS, &val_str))
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let updated = {
            let mut guard = self
                .auto_bootstrap_status
                .write()
                .map_err(|_| AppError::Internal("auto_bootstrap_status lock poisoned".to_string()))?;
            guard.interval_mins = clean;
            if !guard.running {
                guard.last_summary = if clean > 0 {
                    format!("已启用：每 {clean} 分钟自动对账")
                } else {
                    "未启用定时自动对账".to_string()
                };
            }
            guard.clone()
        };
        self.auto_bootstrap_notify.notify_waiters();
        self.record_info(if clean > 0 {
            format!("定时自动对账已设为每 {clean} 分钟一次")
        } else {
            "定时自动对账已关闭".to_string()
        });
        Ok(updated)
    }

    /// Spawns a low-priority background loop that reconciles up to 32 retention/trashed assets
    /// every 5 minutes even when no mobile devices are actively submitting manifests.
    /// Automatically yields whenever a maintenance job holds `maintenance_lock`.
    pub fn spawn_retention_reconcile_loop(self: &Arc<Self>) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut sleep_secs = 300u64;
            loop {
                tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
                // Peek maintenance_lock and drop immediately: yields politely during active
                // admin jobs without holding maintenance_lock (so Web UI clicks never hit 409).
                if engine.maintenance_lock.try_lock().is_err() {
                    sleep_secs = 300;
                    continue;
                }
                match engine.reconcile_retention_status_with_more().await {
                    Ok((restored, has_more)) => {
                        if restored > 0 {
                            engine.record_info(format!(
                                "后台留存巡检：检测到 {restored} 项资产已在 Immich 恢复为正常状态"
                            ));
                        }
                        // Poll every 60s when draining a large trashed/retention backlog, 300s when idle.
                        sleep_secs = if has_more { 60 } else { 300 };
                    }
                    Err(e) => {
                        tracing::warn!("background retention reconcile tick failed: {e}");
                        sleep_secs = 300;
                    }
                }
            }
        });
    }

    /// Spawns a background scheduler that periodically calls [`SyncEngine::bootstrap_from_immich`]
    /// according to the user-configured interval (`0` = paused).
    pub fn spawn_auto_bootstrap_loop(self: &Arc<Self>) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let interval_mins = engine.get_auto_bootstrap_status().interval_mins;
                if interval_mins == 0 {
                    engine.auto_bootstrap_notify.notified().await;
                    continue;
                }
                let sleep_fut = tokio::time::sleep(Duration::from_secs(interval_mins * 60));
                tokio::select! {
                    _ = sleep_fut => {},
                    _ = engine.auto_bootstrap_notify.notified() => {
                        continue;
                    }
                }
                let current_mins = engine.get_auto_bootstrap_status().interval_mins;
                if current_mins == 0 {
                    continue;
                }
                if let Ok(mut guard) = engine.auto_bootstrap_status.write() {
                    guard.running = true;
                }
                let run_ts = Utc::now().timestamp();
                let summary = match engine.bootstrap_from_immich().await {
                    Ok(res) => format!(
                        "自动对账成功：活跃 {} / 留存 {} / 清理幽灵 {}",
                        res.active_count, res.archived_count, res.pruned_count
                    ),
                    Err(e) => {
                        engine.record_warn(format!("定时自动对账失败：{e}"));
                        format!("上次自动对账失败：{e}")
                    }
                };
                if let Ok(mut guard) = engine.auto_bootstrap_status.write() {
                    guard.running = false;
                    guard.last_run_at = Some(run_ts);
                    guard.last_summary = summary;
                }
            }
        });
    }

    pub async fn list_retention_assets(
        &self,
        limit: usize,
        offset: usize,
    ) -> AppResult<RetentionListResponse> {
        let safe_limit = limit.clamp(1, 200);
        let store = self.store.clone();
        let (total, items) = tokio::task::spawn_blocking(move || {
            store.list_retention_assets(safe_limit, offset)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(RetentionListResponse { total, items })
    }

    pub async fn restore_retention_assets(
        &self,
        asset_ids: Vec<String>,
    ) -> AppResult<RestoreRetentionResponse> {
        let _guard = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let _retention = self.retention_cursor.lock().await;
        for id in &asset_ids {
            if self
                .store
                .get_asset(id)?
                .is_none_or(|a| a.global_status != GlobalStatus::ArchivedRetention)
            {
                return Err(AppError::Conflict("留存状态已变化，请刷新列表".into()));
            }
        }
        if asset_ids.is_empty() {
            return Ok(RestoreRetentionResponse { restored_count: 0 });
        }
        self.immich.restore_from_retention(&asset_ids).await?;
        let count = asset_ids.len();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            store.set_global_status_batch(&asset_ids, GlobalStatus::Active)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        self.record_info(format!("留存相册已恢复 {count} 项资产回活跃库"));
        Ok(RestoreRetentionResponse {
            restored_count: count,
        })
    }

    /// Soft-deletes retention assets into Immich Trash (`force: false`) and marks them
    /// `TRASHED` in the coordinator state machine.
    pub async fn trash_retention_assets(
        &self,
        asset_ids: Vec<String>,
    ) -> AppResult<TrashRetentionResponse> {
        let _guard = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let _retention = self.retention_cursor.lock().await;
        for id in &asset_ids {
            if self
                .store
                .get_asset(id)?
                .is_none_or(|a| a.global_status != GlobalStatus::ArchivedRetention)
            {
                return Err(AppError::Conflict("留存状态已变化，请刷新列表".into()));
            }
        }
        if asset_ids.is_empty() {
            return Ok(TrashRetentionResponse { trashed_count: 0 });
        }
        self.immich.trash_assets(&asset_ids).await?;
        let count = asset_ids.len();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            store.set_global_status_batch(&asset_ids, GlobalStatus::Trashed)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        self.record_info(format!("留存相册已移入 Immich 回收站 {count} 项资产（软删）"));
        Ok(TrashRetentionResponse {
            trashed_count: count,
        })
    }

    pub async fn delete_device(&self, device_id: &str) -> AppResult<DeleteDeviceResponse> {
        let _guard = self.deletion_lock.lock().await;
        let did = device_id.trim().to_string();
        if did.is_empty() {
            return Err(AppError::BadRequest("device_id cannot be empty".to_string()));
        }
        let store = self.store.clone();
        self.delete_plans
            .lock()
            .map_err(|_| AppError::Internal("plan lock".into()))?
            .remove(&did);
        let did_for_db = did.clone();
        let (removed_dev, removed_links) =
            tokio::task::spawn_blocking(move || store.delete_device(&did_for_db))
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        if removed_dev == 0 {
            return Err(AppError::NotFound(format!("device '{did}' not found")));
        }
        self.record_info(format!(
            "已移除设备 '{did}'（清理 {removed_links} 条本机映射，未触碰 Immich 原图）"
        ));
        Ok(DeleteDeviceResponse {
            device_id: did,
            removed_device_assets: removed_links,
        })
    }

    pub async fn media_slot(&self) -> AppResult<tokio::sync::OwnedSemaphorePermit> {
        self.heic_transcode_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("media semaphore closed".into()))
    }

    /// Opt-in full-resolution HEIC -> high-quality JPG conversion powered by `heif-convert` /
    /// `heif-dec` (bounded to 2 concurrent transcodes). Preserves existing EXIF or losslessly
    /// injects `canonical_taken_at` when missing.
    pub async fn transcode_heic_to_jpg_fullres(
        &self,
        input_bytes: &[u8],
        patch_exif: bool,
        canonical_taken_at: i64,
        tz_offset_seconds: i32,
    ) -> AppResult<(Vec<u8>, bool)> {
        let bin = detect_heif_converter().ok_or_else(|| {
            AppError::Internal("heif-convert is not installed on this coordinator".to_string())
        })?;

        let temp_root = self.config.temp_dir();
        tokio::fs::create_dir_all(&temp_root).await?;
        let work_dir = tempfile::tempdir_in(&temp_root)?;
        let in_path = work_dir.path().join("input.heic");
        let out_path = work_dir.path().join("output.jpg");
        tokio::fs::write(&in_path, input_bytes).await?;

        let status = tokio::time::timeout(
            Duration::from_secs(60),
            tokio::process::Command::new(bin)
                .kill_on_drop(true)
                .arg("-q")
                .arg("95")
                .arg(&in_path)
                .arg(&out_path)
                .output(),
        )
        .await
        .map_err(|_| AppError::Internal("HEIC transcode timed out".to_string()))?
        .map_err(|e| AppError::Internal(format!("failed to invoke {bin}: {e}")))?;

        if !status.status.success() {
            let stderr = String::from_utf8_lossy(&status.stderr);
            return Err(AppError::Internal(format!(
                "{bin} exited with {}: {}",
                status.status,
                stderr.trim()
            )));
        }

        // Single-image HEIC writes `output.jpg`; multi-image / Portrait HEIC writes `output-1.jpg`.
        let resolved_out = if out_path.exists() {
            out_path
        } else {
            let primary_numbered = work_dir.path().join("output-1.jpg");
            if primary_numbered.exists() {
                primary_numbered
            } else {
                let mut best: Option<(u64, std::path::PathBuf)> = None;
                let mut entries = tokio::fs::read_dir(work_dir.path()).await?;
                while let Some(ent) = entries.next_entry().await? {
                    let p = ent.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("jpg") {
                        let len = ent.metadata().await.map(|m| m.len()).unwrap_or(0);
                        if best.as_ref().map(|(b, _)| len > *b).unwrap_or(true) {
                            best = Some((len, p));
                        }
                    }
                }
                best.map(|(_, p)| p).ok_or_else(|| {
                    AppError::Internal(format!("{bin} produced no JPEG output file"))
                })?
            }
        };

        if tokio::fs::metadata(&resolved_out).await?.len() > 80 * 1024 * 1024 {
            return Err(AppError::BadRequest("转码输出超过 80 MiB".into()));
        }
        let jpg_bytes = tokio::fs::read(&resolved_out).await?;
        if jpg_bytes.len() < 4 || jpg_bytes[0] != 0xFF || jpg_bytes[1] != 0xD8 {
            return Err(AppError::Internal(
                "HEIC transcode output is not a valid JPEG".to_string(),
            ));
        }

        if patch_exif && canonical_taken_at > 0
            && let Some(patched) =
                inject_jpeg_exif_lossless(&jpg_bytes, canonical_taken_at, tz_offset_seconds)
        {
            return Ok((patched, true));
        }

        Ok((jpg_bytes, false))
    }

    /// Starts an incremental background task that streams unindexed active JPEG/PNG assets from
    /// Immich and computes their metadata-stripped `IMAGE_PAYLOAD` SHA-1 aliases.
    ///
    /// `concurrency` controls how many originals are downloaded/hashed in parallel (clamped to
    /// `1..=MAX_PAYLOAD_INDEX_CONCURRENCY`). The run can be stopped cooperatively via
    /// [`SyncEngine::stop_payload_hash_indexing`]; already-written aliases are kept so the next run
    /// resumes incrementally.
    pub async fn start_payload_hash_indexing(
        &self,
        concurrency: usize,
    ) -> AppResult<PayloadIndexStatus> {
        let concurrency = concurrency.clamp(1, MAX_PAYLOAD_INDEX_CONCURRENCY);
        {
            let guard = self
                .payload_index_status
                .read()
                .map_err(|_| AppError::Internal("payload_index_status lock poisoned".to_string()))?;
            if guard.running {
                return Ok(guard.clone());
            }
        }

        let store = self.store.clone();
        let candidates = tokio::task::spawn_blocking(move || store.list_unindexed_payload_image_ids())
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let now = Utc::now().timestamp();
        let total = candidates.len();
        if total == 0 {
            let done_status = PayloadIndexStatus {
                running: false,
                total_candidates: 0,
                processed: 0,
                indexed: 0,
                skipped: 0,
                failed: 0,
                last_started_at: Some(now),
                last_finished_at: Some(now),
                message: "所有活跃 JPEG/PNG 图片均已完成图像流去重索引".to_string(),
                concurrency,
                cancelled: false,
            };
            if let Ok(mut guard) = self.payload_index_status.write() {
                *guard = done_status.clone();
            }
            return Ok(done_status);
        }

        let initial = PayloadIndexStatus {
            running: true,
            total_candidates: total,
            processed: 0,
            indexed: 0,
            skipped: 0,
            failed: 0,
            last_started_at: Some(now),
            last_finished_at: None,
            message: format!(
                "正在后台以 {concurrency} 路并发为 {total} 张 JPEG/PNG 图片建立去 EXIF 纯图像流去重索引..."
            ),
            concurrency,
            cancelled: false,
        };
        {
            let mut guard = self
                .payload_index_status
                .write()
                .map_err(|_| AppError::Internal("payload_index_status lock poisoned".to_string()))?;
            // Re-check under the write lock to avoid two concurrent starts racing each other.
            if guard.running {
                return Ok(guard.clone());
            }
            self.payload_index_cancel.store(false, Ordering::SeqCst);
            *guard = initial.clone();
        }

        let status_arc = self.payload_index_status.clone();
        let cancel_flag = self.payload_index_cancel.clone();
        let immich = self.immich.clone();
        let store_bg = self.store.clone();
        let media = self.heic_transcode_sem.clone();

        tokio::spawn(async move {
            let sem = Arc::new(tokio::sync::Semaphore::new(concurrency));
            let mut handles = Vec::new();

            for (asset_id, _filename) in candidates {
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                let permit = match sem.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                // A stop may have been requested while waiting for a free worker slot.
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                let immich = immich.clone();
                let store = store_bg.clone();
                let media = media.clone();
                let status_arc = status_arc.clone();
                let cancel_flag = cancel_flag.clone();

                handles.push(tokio::spawn(async move {
                    let _permit = permit;
                    if cancel_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    enum Outcome {
                        Indexed,
                        Skipped,
                        Failed,
                    }

                    let Ok(_slot) = media.acquire().await else {
                        return;
                    };
                    let outcome = match immich.download_original(&asset_id).await {
                        Ok(resp) => match crate::immich::bounded_body(resp, 80 * 1024 * 1024).await
                        {
                            Ok(bytes) => {
                                let psha = tokio::task::spawn_blocking(move || {
                                    compute_image_payload_sha1(&bytes)
                                })
                                .await
                                .ok()
                                .flatten();

                                if let Some(hash) = psha {
                                    let aid = asset_id.clone();
                                    let ts = Utc::now().timestamp();
                                    let saved = tokio::task::spawn_blocking(move || {
                                        store.upsert_hash_alias(
                                            &hash,
                                            &aid,
                                            HashAliasKind::ImagePayload,
                                            ts,
                                        )
                                    })
                                    .await;
                                    match saved {
                                        Ok(Ok(())) => Outcome::Indexed,
                                        _ => Outcome::Failed,
                                    }
                                } else {
                                    let aid = asset_id.clone();
                                    let ts = Utc::now().timestamp();
                                    match tokio::task::spawn_blocking(move || {
                                        store.mark_payload_skipped(&aid, ts)
                                    })
                                    .await
                                    {
                                        Ok(Ok(())) => Outcome::Skipped,
                                        _ => Outcome::Failed,
                                    }
                                }
                            }
                            Err(_) => Outcome::Failed,
                        },
                        Err(_) => Outcome::Failed,
                    };

                    if let Ok(mut st) = status_arc.write() {
                        st.processed += 1;
                        match outcome {
                            Outcome::Indexed => st.indexed += 1,
                            Outcome::Skipped => st.skipped += 1,
                            Outcome::Failed => st.failed += 1,
                        }
                        st.message = if cancel_flag.load(Ordering::SeqCst) {
                            format!(
                                "正在停止索引（等待当前文件完成）：已处理 {}/{}",
                                st.processed, st.total_candidates
                            )
                        } else {
                            format!(
                                "索引进行中（{} 路）：已处理 {}/{}（成功 {} / 跳过 {} / 失败 {}）",
                                st.concurrency,
                                st.processed,
                                st.total_candidates,
                                st.indexed,
                                st.skipped,
                                st.failed
                            )
                        };
                    }
                }));
            }

            for h in handles {
                if h.await.is_err()
                    && let Ok(mut st) = status_arc.write()
                {
                    st.failed += 1;
                    st.processed += 1;
                }
            }

            let stopped = cancel_flag.load(Ordering::SeqCst);
            let finished_at = Utc::now().timestamp();
            if let Ok(mut st) = status_arc.write() {
                st.running = false;
                st.cancelled = stopped;
                st.last_finished_at = Some(finished_at);
                st.message = if stopped {
                    format!(
                        "已手动停止：已完成 {}/{}（成功 {}），已写入的索引永久保留，下次可继续增量构建",
                        st.processed, st.total_candidates, st.indexed
                    )
                } else {
                    format!(
                        "索引完成：新增 {} 项，跳过 {} 项，失败 {} 项",
                        st.indexed, st.skipped, st.failed
                    )
                };
            }
        });

        Ok(initial)
    }

    /// Requests a cooperative stop of the running payload indexer. In-flight files finish (so no
    /// partial alias is written); queued files are skipped. No-op when nothing is running.
    pub fn stop_payload_hash_indexing(&self) -> AppResult<PayloadIndexStatus> {
        let mut guard = self
            .payload_index_status
            .write()
            .map_err(|_| AppError::Internal("payload_index_status lock poisoned".to_string()))?;
        if guard.running {
            self.payload_index_cancel.store(true, Ordering::SeqCst);
            guard.cancelled = true;
            guard.message = format!(
                "正在停止索引（等待当前文件完成）：已处理 {}/{}",
                guard.processed, guard.total_candidates
            );
        }
        Ok(guard.clone())
    }

    /// Scans cached time-fix data with a maximum page size of 200.
    pub async fn scan_time_fix_candidates(
        &self,
        query: crate::models::TimeFixScanQuery,
    ) -> AppResult<crate::models::TimeFixScanResponse> {
        self.scan_time_fix_candidates_inner(query, Some(200)).await
    }

    /// Returns all matching assets from the requested offset for bulk operations.
    pub(crate) async fn scan_time_fix_candidates_unbounded(
        &self,
        query: crate::models::TimeFixScanQuery,
    ) -> AppResult<crate::models::TimeFixScanResponse> {
        self.scan_time_fix_candidates_inner(query, None).await
    }

    fn cached_time_fix_snapshot(&self) -> Option<Arc<TimeFixSnapshot>> {
        let cache = self
            .time_fix_cache
            .read()
            .unwrap_or_else(|e| e.into_inner());
        cache
            .as_ref()
            .filter(|snap| {
                snap.assets_gen == self.store.assets_generation()
                    && snap.default_tz == self.config.default_tz_offset_seconds
                    && Utc::now().timestamp() - snap.built_at <= 900
            })
            .cloned()
    }

    #[doc(hidden)]
    pub fn time_fix_snapshot_builds_for_test(&self) -> usize {
        self.time_fix_snapshot_builds.load(Ordering::Acquire)
    }

    async fn get_or_build_time_fix_snapshot(&self) -> AppResult<Arc<TimeFixSnapshot>> {
        if let Some(snapshot) = self.cached_time_fix_snapshot() {
            return Ok(snapshot);
        }

        // Own the single-flight lock inside a spawned task so caller cancellation cannot
        // release the lock while the 170k blocking build is still executing.
        let build_guard = self.time_fix_build_lock.clone().lock_owned().await;
        if let Some(snapshot) = self.cached_time_fix_snapshot() {
            return Ok(snapshot);
        }

        let store = self.store.clone();
        let time_fix_cache = self.time_fix_cache.clone();
        let build_counter = self.time_fix_snapshot_builds.clone();
        let default_tz = self.config.default_tz_offset_seconds;
        tokio::spawn(async move {
            let _guard = build_guard;
            let gen_before = store.assets_generation();
            let store_for_blocking = store.clone();
            let snapshot =
                tokio::task::spawn_blocking(move || -> AppResult<Arc<TimeFixSnapshot>> {
                    let rows = store_for_blocking.list_active_assets_for_time_scan()?;
                    let now = Utc::now().timestamp();
                    let mut album_set = std::collections::BTreeSet::<String>::new();
                    let mut derived_rows = Vec::with_capacity(rows.len());

                    for row in rows {
                        if let Some(album) = row.album_name.as_deref().map(str::trim)
                            && !album.is_empty()
                            && !album_set.contains(album)
                        {
                            album_set.insert(album.to_owned());
                        }

                        let fn_tz = TimeFixDerivedRow::filename_tz(&row, default_tz);
                        let raw_fn_match = crate::exifnorm::parse_filename_timestamp_with_rule(
                            &row.original_filename,
                            fn_tz,
                            now,
                        );
                        derived_rows.push(TimeFixDerivedRow { row, raw_fn_match });
                    }

                    Ok(Arc::new(TimeFixSnapshot {
                        assets_gen: gen_before,
                        default_tz,
                        built_at: now,
                        rows: derived_rows,
                        albums: album_set.into_iter().collect(),
                    }))
                })
                .await
                .map_err(|e| AppError::Internal(format!("time-fix snapshot join error: {e}")))??;

            build_counter.fetch_add(1, Ordering::AcqRel);

            // A concurrent asset update invalidates this build for future requests.
            {
                let mut cache = time_fix_cache.write().unwrap_or_else(|e| e.into_inner());
                if store.assets_generation() == gen_before {
                    *cache = Some(Arc::clone(&snapshot));
                }
            }

            Ok(snapshot)
        })
        .await
        .map_err(|e| AppError::Internal(format!("time-fix snapshot task join error: {e}")))?
    }

    async fn scan_time_fix_candidates_inner(
        &self,
        query: crate::models::TimeFixScanQuery,
        max_limit: Option<usize>,
    ) -> AppResult<crate::models::TimeFixScanResponse> {
        let snapshot = self.get_or_build_time_fix_snapshot().await?;
        tokio::task::spawn_blocking(move || {
            let now = Utc::now().timestamp();
            let default_tz = snapshot.default_tz;
            let category = query
                .category
                .as_deref()
                .unwrap_or("filename_mismatch")
                .trim()
                .to_ascii_lowercase();
            let min_delta = query.min_delta_secs.unwrap_or(3600).max(0);
            let include_later = query
                .direction
                .as_deref()
                .map(|s| s.trim().eq_ignore_ascii_case("all"))
                .unwrap_or(false);
            let album_filter = query
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let media_filter = query
                .media_type
                .as_deref()
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty() && s != "ALL");
            let rule_filter = query
                .rule
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let search_q = query
                .q
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            // Bulk callers may still supply the legacy 200_000 query limit.
            // An unbounded scan must ignore that limit entirely.
            let limit = match max_limit {
                Some(max) => query.limit.unwrap_or(50).clamp(1, max),
                None => usize::MAX,
            };
            let offset = query.offset.unwrap_or(0);

            let mut summary = crate::models::TimeFixScanSummary {
                total_active: snapshot.rows.len(),
                default_tz_offset_seconds: default_tz,
                ..Default::default()
            };
            let mut rule_count_map = std::collections::BTreeMap::<&str, usize>::new();
            let mut matched = Vec::<(usize, i64, i64)>::new();

            // Share the classification logic between scanning and page materialization.
            // Both passes use the same request timestamp and cached filename match.
            let classify = |d: &TimeFixDerivedRow| {
                let row = &d.row;
                let is_suspicious = row.canonical_taken_at < 631_152_000
                    || row.canonical_taken_at > now + 86_400;

                // Preserve plausible earlier capture dates for chat/app exports.
                let fn_match = d.raw_fn_match.filter(|m| {
                    !(m.is_export_time && !is_suspicious && m.timestamp > row.canonical_taken_at)
                });
                let delta_seconds = fn_match.map(|m| m.timestamp - row.canonical_taken_at);
                let is_exact_tz_shift = default_tz != 0
                    && delta_seconds
                        .map(|d| (d.abs() - i64::from(default_tz.abs())).abs() <= 300)
                        .unwrap_or(false);
                let is_fn_mismatch = delta_seconds
                    .map(|d| {
                        if include_later {
                            d.abs() >= min_delta
                        } else {
                            d <= -min_delta
                                || (is_suspicious && d.abs() >= min_delta)
                                || (is_exact_tz_shift && d.abs() >= min_delta)
                        }
                    })
                    .unwrap_or(false);
                let is_missing_exif = row.exif_status == ExifStatus::MissingExif;
                let is_video_tz = row.exif_status == ExifStatus::VideoTzShifted
                    || (row.media_type == MediaType::Video && is_exact_tz_shift);

                (
                    fn_match,
                    delta_seconds,
                    is_fn_mismatch,
                    is_suspicious,
                    is_missing_exif,
                    is_video_tz,
                )
            };

            for (index, d) in snapshot.rows.iter().enumerate() {
                let row = &d.row;
                let (
                    fn_match,
                    delta_seconds,
                    is_fn_mismatch,
                    is_suspicious,
                    is_missing_exif,
                    is_video_tz,
                ) = classify(d);

                if is_fn_mismatch {
                    summary.filename_mismatch += 1;
                }
                if is_suspicious {
                    summary.suspicious_date += 1;
                }
                if is_fn_mismatch || is_suspicious || is_video_tz {
                    summary.anomaly_union += 1;
                }
                if is_missing_exif {
                    summary.missing_exif += 1;
                }
                if is_video_tz {
                    summary.video_tz_shifted += 1;
                }

                let cat_ok = match category.as_str() {
                    "filename_mismatch" => is_fn_mismatch,
                    "suspicious" => is_suspicious,
                    "missing_exif" => is_missing_exif,
                    "video_tz" => is_video_tz,
                    "all" => true,
                    _ => is_fn_mismatch || is_suspicious || is_missing_exif || is_video_tz,
                };
                if !cat_ok {
                    continue;
                }

                // Rule counts are category-scoped, before the remaining filters.
                if let Some(m) = fn_match {
                    *rule_count_map.entry(m.rule).or_insert(0) += 1;
                }

                if let Some(rf) = rule_filter
                    && fn_match.map(|m| m.rule) != Some(rf)
                {
                    continue;
                }
                if let Some(alb_f) = album_filter {
                    let cur_alb = row.album_name.as_deref().unwrap_or("");
                    if alb_f == "__NONE__" {
                        if !cur_alb.is_empty() {
                            continue;
                        }
                    } else if cur_alb != alb_f {
                        continue;
                    }
                }
                if let Some(ref mf) = media_filter
                    && row.media_type.as_str() != mf
                {
                    continue;
                }
                if let Some(ref q) = search_q
                    && !row.original_filename.to_ascii_lowercase().contains(q)
                    && !row
                        .album_name
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
                {
                    continue;
                }
                if let Some(df) = query.date_from
                    && row.canonical_taken_at < df
                {
                    continue;
                }
                if let Some(dt) = query.date_to
                    && row.canonical_taken_at > dt
                {
                    continue;
                }

                matched.push((
                    index,
                    delta_seconds.unwrap_or(0).abs(),
                    row.canonical_taken_at,
                ));
            }

            // Stable sorting preserves the original row order for equal keys.
            if category == "filename_mismatch" {
                matched.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
            }

            let mut rule_counts: Vec<crate::models::TimeFixRuleCount> = rule_count_map
                .into_iter()
                .map(|(rule, count)| crate::models::TimeFixRuleCount {
                    rule: rule.to_owned(),
                    count,
                })
                .collect();
            rule_counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.rule.cmp(&b.rule)));

            let total_matched = matched.len();
            let page: Vec<crate::models::TimeFixCandidate> = matched
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(index, _, _)| {
                    let d = &snapshot.rows[index];
                    let row = &d.row;
                    let (
                        fn_match,
                        delta_seconds,
                        is_fn_mismatch,
                        is_suspicious,
                        is_missing_exif,
                        is_video_tz,
                    ) = classify(d);
                    let fn_tz = TimeFixDerivedRow::filename_tz(row, default_tz);

                    let mut reasons = Vec::new();
                    if is_fn_mismatch {
                        reasons.push("filename_mismatch".to_string());
                    }
                    if is_suspicious {
                        reasons.push("suspicious".to_string());
                    }
                    if is_missing_exif {
                        reasons.push("missing_exif".to_string());
                    }
                    if is_video_tz {
                        reasons.push("video_tz".to_string());
                    }

                    crate::models::TimeFixCandidate {
                        immich_asset_id: row.immich_asset_id.clone(),
                        original_filename: row.original_filename.clone(),
                        media_type: row.media_type,
                        album_name: row.album_name.clone(),
                        is_live_photo: row.live_photo_video_id.is_some(),
                        live_photo_video_id: row.live_photo_video_id.clone(),
                        exif_status: row.exif_status,
                        current_taken_at: row.canonical_taken_at,
                        current_tz_offset: row.tz_offset_seconds,
                        target_tz_offset: fn_tz,
                        suggested_taken_at: fn_match.map(|m| m.timestamp),
                        suggested_rule: fn_match.map(|m| m.rule.to_string()),
                        delta_seconds,
                        reasons,
                    }
                })
                .collect();

            Ok(crate::models::TimeFixScanResponse {
                summary,
                albums: snapshot.albums.clone(),
                rule_counts,
                total_matched,
                items: page,
            })
        })
        .await
        .map_err(|e| AppError::Internal(format!("time-fix scan join error: {e}")))?
    }

    /// Applies batch timestamp updates to Immich (`PUT /api/assets/{id}` — preserving original file
    /// bytes & SHA-1), synchronizes companion Live Photo video timestamps, updates Coordinator SQLite
    /// transactionally (preserving `MissingExif` so mobile downloads continue lossless EXIF injection),
    /// and logs every change into `time_fix_history` for one-click undo.
    pub async fn apply_time_fixes(
        &self,
        req: crate::models::TimeFixApplyRequest,
    ) -> AppResult<crate::models::TimeFixApplyResponse> {
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        self.apply_time_chunk(req, operation_id("tf")).await
    }

    async fn apply_time_chunk(
        &self,
        req: crate::models::TimeFixApplyRequest,
        batch_id: String,
    ) -> AppResult<crate::models::TimeFixApplyResponse> {
        if req.items.is_empty() {
            return Err(AppError::BadRequest("items must not be empty".to_string()));
        }
        let mut ids = std::collections::HashSet::new();
        if req.items.iter().any(|it| !ids.insert(&it.immich_asset_id)) {
            return Err(AppError::BadRequest("重复的修复资产".into()));
        }
        let batch_note = req
            .batch_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Web 手动/批量时间修复")
            .to_string();

        enum ApplyOutcome {
            Updated { companion_updated: bool },
            Failed(String),
        }

        let sem = Arc::new(tokio::sync::Semaphore::new(4));
        let mut handles = Vec::with_capacity(req.items.len());

        for item in req.items {
            let sem = sem.clone();
            let store = self.store.clone();
            let immich = self.immich.clone();
            let batch_id = batch_id.clone();
            let batch_note = batch_note.clone();

            handles.push(tokio::spawn(async move {
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return ApplyOutcome::Failed(format!("{}: semaphore closed", item.immich_asset_id)),
                };

                let store_lookup = store.clone();
                let aid = item.immich_asset_id.clone();
                let existing = match tokio::task::spawn_blocking(move || {
                    store_lookup.get_asset_for_time_fix(&aid)
                })
                .await
                {
                    Ok(Ok(row)) => row,
                    Ok(Err(e)) => {
                        return ApplyOutcome::Failed(format!("{}: SQLite 查询失败: {e}", item.immich_asset_id));
                    }
                    Err(e) => {
                        return ApplyOutcome::Failed(format!("{}: join error: {e}", item.immich_asset_id));
                    }
                };

                let Some(row) = existing else {
                    return ApplyOutcome::Failed(format!("{}: 资产不存在", item.immich_asset_id));
                };

                let companion = if let Some(vid) = &row.live_photo_video_id {
                    match store.get_asset_for_time_fix(vid) {
                        Ok(Some(video)) => Some(video),
                        _ => {
                            return ApplyOutcome::Failed(format!(
                                "{}: 缺少伴生视频原始时间，请先对账",
                                row.original_filename
                            ));
                        }
                    }
                } else {
                    None
                };
                let new_tz = item.new_tz_offset.unwrap_or(row.tz_offset_seconds);
                let Some(iso_str) =
                    crate::exifnorm::format_rfc3339_with_offset(item.new_taken_at, new_tz)
                else {
                    return ApplyOutcome::Failed(format!("{}: 无效的时间戳或时区偏移", row.original_filename));
                };

                if let Err(e) = immich
                    .update_asset_datetime(&row.immich_asset_id, &iso_str)
                    .await
                {
                    return ApplyOutcome::Failed(format!("{}: {e}", row.original_filename));
                }

                // Immich PUT /api/assets/{id} only updates Immich DB & .xmp sidecar, NOT the raw
                // image bytes; preserve MissingExif so ?patch_exif=true keeps injecting lossless EXIF on pull.
                let next_exif_status = match row.exif_status {
                    ExifStatus::MissingExif => ExifStatus::MissingExif,
                    ExifStatus::VideoTzShifted | ExifStatus::Ok => ExifStatus::Ok,
                };

                let rule_note = item
                    .rule_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&batch_note)
                    .to_string();

                let store_u = store.clone();
                let b_id = batch_id.clone();
                let row_clone = row.clone();
                let new_ts = item.new_taken_at;
                match tokio::task::spawn_blocking(move || {
                    store_u.apply_asset_time_fix_and_record_history(
                        &b_id,
                        &row_clone.immich_asset_id,
                        &row_clone.original_filename,
                        row_clone.canonical_taken_at,
                        row_clone.tz_offset_seconds,
                        row_clone.tz_offset_explicit,
                        row_clone.exif_status,
                        new_ts,
                        new_tz,
                        next_exif_status,
                        &rule_note,
                    )
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        return ApplyOutcome::Failed(format!("{}: 本地库更新失败: {e}", row.original_filename));
                    }
                    Err(e) => {
                        return ApplyOutcome::Failed(format!("{}: 本地库写入异常: {e}", row.original_filename));
                    }
                }

                let mut companion_updated = false;
                if let Some(video) = companion {
                    if let Err(e) = immich
                        .update_asset_datetime(&video.immich_asset_id, &iso_str)
                        .await
                    {
                        return ApplyOutcome::Failed(format!("主图已更新，伴生视频失败: {e}"));
                    }
                    if let Err(e) = store.apply_asset_time_fix_and_record_history(
                        &batch_id,
                        &video.immich_asset_id,
                        &video.original_filename,
                        video.canonical_taken_at,
                        video.tz_offset_seconds,
                        video.tz_offset_explicit,
                        video.exif_status,
                        new_ts,
                        new_tz,
                        ExifStatus::Ok,
                        "实况伴生视频",
                    ) {
                        return ApplyOutcome::Failed(format!("伴生视频已更新，本地记录失败: {e}"));
                    }
                    companion_updated = true;
                }
                ApplyOutcome::Updated { companion_updated }
            }));
        }

        let mut updated_count = 0usize;
        let mut companion_updated_count = 0usize;
        let mut failed_count = 0usize;
        let mut errors = Vec::new();

        for h in handles {
            match h.await {
                Ok(ApplyOutcome::Updated { companion_updated }) => {
                    updated_count += 1;
                    if companion_updated {
                        companion_updated_count += 1;
                    }
                }
                Ok(ApplyOutcome::Failed(msg)) => {
                    failed_count += 1;
                    errors.push(msg);
                }
                Err(e) => {
                    failed_count += 1;
                    errors.push(format!("task join error: {e}"));
                }
            }
        }

        self.record_info(format!(
            "时间修复批次 {batch_id} 完成：成功 {updated_count} 项（含实况伴生视频 {companion_updated_count} 项），失败 {failed_count} 项"
        ));

        Ok(crate::models::TimeFixApplyResponse {
            batch_id,
            updated_count,
            companion_updated_count,
            failed_count,
            errors,
        })
    }

    pub async fn list_time_fix_history(
        &self,
        limit: usize,
        offset: usize,
    ) -> AppResult<crate::models::TimeFixHistoryResponse> {
        let store = self.store.clone();
        let batches =
            tokio::task::spawn_blocking(move || store.list_time_fix_batches(limit, offset))
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;
        Ok(crate::models::TimeFixHistoryResponse { batches })
    }

    pub async fn undo_time_fix_batch(
        &self,
        batch_id: &str,
    ) -> AppResult<crate::models::TimeFixUndoResponse> {
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let bid = batch_id.trim().to_string();
        if bid.is_empty() {
            return Err(AppError::BadRequest("batch_id must not be empty".to_string()));
        }
        let store = self.store.clone();
        let bid_for_q = bid.clone();
        let rows = tokio::task::spawn_blocking(move || store.get_time_fix_batch_items(&bid_for_q))
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        if rows.is_empty() {
            return Err(AppError::NotFound(format!("batch '{bid}' not found")));
        }

        enum UndoOutcome {
            Reverted,
            Failed(String),
        }

        use futures_util::stream::{self, StreamExt};

        let unreverted: Vec<_> = rows.into_iter().filter(|r| r.reverted_at.is_none()).collect();
        let store = self.store.clone();
        let immich = self.immich.clone();

        let outcomes: Vec<UndoOutcome> = stream::iter(unreverted)
            .map(|row| {
                let store = store.clone();
                let immich = immich.clone();
                async move {
                    // Spawn each active item independently so an HTTP disconnect cannot cancel
                    // local SQLite revert after Immich already accepted the datetime update,
                    // while buffer_unordered(4) ensures at most 4 tasks are ever spawned at once.
                    match tokio::spawn(async move {
                        match immich.get_asset_info(&row.immich_asset_id).await {
                            Ok(Some(current)) if current.taken_at == row.new_taken_at => {}
                            _ => {
                                return UndoOutcome::Failed(format!(
                                    "{}: 无法验证远端当前时间或已发生修改",
                                    row.original_filename
                                ));
                            }
                        }
                        let store_check = store.clone();
                        let row_for_check = row.clone();
                        match tokio::task::spawn_blocking(move || {
                            store_check.can_undo(&row_for_check)
                        })
                        .await
                        {
                            Ok(Ok(true)) => {}
                            Ok(Ok(false)) => {
                                return UndoOutcome::Failed(format!(
                                    "{}: 已有后续修改，跳过撤销",
                                    row.original_filename
                                ));
                            }
                            Ok(Err(e)) => return UndoOutcome::Failed(e.to_string()),
                            Err(e) => {
                                return UndoOutcome::Failed(format!(
                                    "{}: 撤销校验异常: {e}",
                                    row.original_filename
                                ));
                            }
                        }
                        let Some(iso_str) = crate::exifnorm::format_rfc3339_with_offset(
                            row.old_taken_at,
                            row.old_tz_offset,
                        ) else {
                            return UndoOutcome::Failed(format!(
                                "{}: 原始时间戳格式无效",
                                row.original_filename
                            ));
                        };

                        if let Err(e) = immich
                            .update_asset_datetime(&row.immich_asset_id, &iso_str)
                            .await
                        {
                            return UndoOutcome::Failed(format!("{}: {e}", row.original_filename));
                        }

                        let store_u = store.clone();
                        let aid = row.immich_asset_id.clone();
                        let fname = row.original_filename.clone();
                        let row_id = row.id;
                        let old_ts = row.old_taken_at;
                        let old_tz = row.old_tz_offset;
                        let old_exp = row.old_tz_explicit;
                        let old_status = row.old_exif_status;

                        match tokio::task::spawn_blocking(move || {
                            store_u.revert_asset_and_mark_history_row(
                                row_id,
                                &aid,
                                old_ts,
                                old_tz,
                                old_exp,
                                old_status,
                            )
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                return UndoOutcome::Failed(format!(
                                    "{fname}: 本地库撤销失败: {e}"
                                ));
                            }
                            Err(e) => {
                                return UndoOutcome::Failed(format!(
                                    "{fname}: 本地库写入异常: {e}"
                                ));
                            }
                        }

                        // Companion assets have their own before/after rows. Never infer an
                        // unknown historical video timestamp from its still.
                        UndoOutcome::Reverted
                    })
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(e) => UndoOutcome::Failed(format!("task join error: {e}")),
                    }
                }
            })
            .buffer_unordered(4)
            .collect()
            .await;

        let mut reverted_count = 0usize;
        let mut failed_count = 0usize;
        let mut errors = Vec::new();

        for outcome in outcomes {
            match outcome {
                UndoOutcome::Reverted => reverted_count += 1,
                UndoOutcome::Failed(msg) => {
                    failed_count += 1;
                    errors.push(msg);
                }
            }
        }

        self.record_info(format!(
            "已撤销时间修复批次 {bid}：恢复 {reverted_count} 项，失败 {failed_count} 项"
        ));

        Ok(crate::models::TimeFixUndoResponse {
            batch_id: bid,
            reverted_count,
            failed_count,
            errors,
        })
    }
}
