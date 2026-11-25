use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::exifnorm::normalize_capture_time;
use crate::immich::ImmichClient;
use crate::models::{
    AckCleanedRequest, AckCleanedResponse, AckPulledRequest, AckPulledResponse, AssetOrigin,
    AssetRecord, BootstrapResponse, CheckHashesRequest, CheckHashesResponse, ConfirmDeletesRequest,
    ConfirmDeletesResponse, DeletedCandidate, DeviceAssetRecord, DeviceAssetState, ExifStatus,
    GlobalStatus, LinkedItem, ManifestRequest, ManifestResponse, MediaType, PendingLocalCleanup,
    PullBatchQuery, PullBatchResponse, PullSummary, UploadResponse,
};
use crate::store::Store;

pub struct SyncEngine {
    pub config: Config,
    pub store: Arc<Store>,
    pub immich: Arc<ImmichClient>,
}

impl SyncEngine {
    pub fn new(config: Config, store: Arc<Store>, immich: Arc<ImmichClient>) -> Self {
        Self {
            config,
            store,
            immich,
        }
    }

    pub async fn bootstrap_from_immich(&self) -> AppResult<BootstrapResponse> {
        let summaries = self.immich.fetch_all_timeline_assets().await?;
        let now = Utc::now().timestamp();
        let mut active_count = 0usize;
        let mut archived_count = 0usize;

        let records: Vec<AssetRecord> = summaries
            .into_iter()
            .map(|s| {
                match s.global_status {
                    GlobalStatus::Active => active_count += 1,
                    GlobalStatus::ArchivedRetention => archived_count += 1,
                    GlobalStatus::DeletedPermanent => {}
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
        let imported =
            tokio::task::spawn_blocking(move || store.upsert_assets_batch_authoritative(&records))
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(BootstrapResponse {
            imported_or_updated: imported,
            active_count,
            archived_count,
        })
    }

    /// Reconcile assets previously moved to retention:
    /// - If user unarchived them in Immich Web -> transition back to ACTIVE
    /// - If user permanently emptied trash in Immich Web -> transition to DELETED_PERMANENT
    pub async fn reconcile_retention_status(&self) -> AppResult<usize> {
        let store = self.store.clone();
        let archived_ids =
            tokio::task::spawn_blocking(move || store.list_archived_retention_asset_ids())
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let mut restored = Vec::new();
        let mut deleted = Vec::new();

        for id in archived_ids {
            match self.immich.get_asset_info(&id).await? {
                None => deleted.push(id),
                Some(info) => match info.global_status {
                    GlobalStatus::Active => restored.push(id),
                    GlobalStatus::DeletedPermanent => deleted.push(id),
                    GlobalStatus::ArchivedRetention => {}
                },
            }
        }

        let restored_count = restored.len();
        if !restored.is_empty() || !deleted.is_empty() {
            let store = self.store.clone();
            tokio::task::spawn_blocking(move || -> AppResult<()> {
                store.set_global_status_batch(&restored, GlobalStatus::Active)?;
                store.set_global_status_batch(&deleted, GlobalStatus::DeletedPermanent)?;
                Ok(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("join error: {e}")))??;
        }

        Ok(restored_count)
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

        let restored_count = self.reconcile_retention_status().await?;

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

            for item in &req.items {
                match present_map.remove(&item.local_id) {
                    None => {
                        need_hash_local_ids.push(item.local_id.clone());
                    }
                    Some(known) => {
                        match known.global_status {
                            GlobalStatus::ArchivedRetention | GlobalStatus::DeletedPermanent => {
                                // Already archived/deleted by another device -> never re-upload;
                                // instruct this device to optionally clean its local copy.
                                pending_local_cleanup.push(PendingLocalCleanup {
                                    local_id: known.local_id,
                                    immich_asset_id: known.immich_asset_id,
                                    original_filename: known.original_filename,
                                });
                            }
                            GlobalStatus::Active => {
                                // Only re-hash if the local file itself was edited (size or mtime changed)
                                if known.file_size != item.file_size
                                    || known.modified_at != item.modified_at
                                {
                                    need_hash_local_ids.push(item.local_id.clone());
                                }
                            }
                        }
                    }
                }
            }

            // Remaining entries in present_map are files that used to exist on this device
            // and are no longer in the gallery -> deletion candidates (only for ACTIVE assets).
            let mut deleted_candidates: Vec<DeletedCandidate> = present_map
                .into_values()
                .filter(|row| row.global_status == GlobalStatus::Active)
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

            Ok(ManifestResponse {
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
        let store = self.store.clone();
        let did = req.device_id.clone();
        let lids = req.local_ids.clone();

        let pairs = tokio::task::spawn_blocking(move || {
            store.resolve_device_local_ids_to_assets(&did, &lids)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        let asset_ids: Vec<String> = pairs.iter().map(|(_, aid)| aid.clone()).collect();
        let album_id = self.immich.archive_and_add_to_retention(&asset_ids).await?;

        let store = self.store.clone();
        let did = req.device_id;
        let archived_count = tokio::task::spawn_blocking(move || {
            store.mark_confirmed_deletes(&did, &pairs)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(ConfirmDeletesResponse {
            archived_count,
            retention_album_id: album_id,
        })
    }

    pub async fn check_hashes(&self, req: CheckHashesRequest) -> AppResult<CheckHashesResponse> {
        let now = Utc::now().timestamp();
        let mut linked = Vec::new();
        let mut unresolved = Vec::new();

        // 1. Check coordinator's local hash_aliases (covers both RAW and EXIF_PATCHED hashes!)
        for item in req.items {
            let norm_sha1 = item.sha1.trim().to_lowercase();
            let store = self.store.clone();
            let sha_clone = norm_sha1.clone();
            let found = tokio::task::spawn_blocking(move || store.lookup_asset_by_sha1(&sha_clone))
                .await
                .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

            if let Some((immich_asset_id, global_status)) = found {
                let rec = DeviceAssetRecord {
                    device_id: req.device_id.clone(),
                    local_id: item.local_id.clone(),
                    immich_asset_id: immich_asset_id.clone(),
                    local_sha1: norm_sha1,
                    file_size: item.file_size,
                    modified_at: item.modified_at,
                    origin: AssetOrigin::Linked,
                    state: DeviceAssetState::Present,
                    last_seen_at: now,
                };
                let store = self.store.clone();
                tokio::task::spawn_blocking(move || store.upsert_device_asset(&rec))
                    .await
                    .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

                linked.push(LinkedItem {
                    local_id: item.local_id,
                    immich_asset_id,
                    global_status,
                });
            } else {
                unresolved.push((item, norm_sha1));
            }
        }

        if unresolved.is_empty() {
            return Ok(CheckHashesResponse {
                linked,
                missing_local_ids: Vec::new(),
            });
        }

        // 2. Ask Immich bulk-upload-check for remaining hashes
        let check_pairs: Vec<(String, String)> = unresolved
            .iter()
            .map(|(it, sha)| (it.local_id.clone(), sha.clone()))
            .collect();
        let matches = self.immich.bulk_upload_check(&check_pairs).await?;
        let match_map: HashMap<String, String> = matches
            .into_iter()
            .map(|m| (m.local_id, m.immich_asset_id))
            .collect();

        let mut missing_local_ids = Vec::new();
        for (item, norm_sha1) in unresolved {
            if let Some(immich_asset_id) = match_map.get(&item.local_id) {
                // Ensure asset exists in coordinator's assets table before linking
                let existing = {
                    let store = self.store.clone();
                    let aid = immich_asset_id.clone();
                    tokio::task::spawn_blocking(move || store.get_asset(&aid))
                        .await
                        .map_err(|e| AppError::Internal(format!("join error: {e}")))??
                };

                let needs_enrich = existing
                    .as_ref()
                    .map(|a| a.raw_sha1.is_empty() || a.file_size <= 0)
                    .unwrap_or(true);

                let global_status = if !needs_enrich {
                    existing.unwrap().global_status
                } else if let Some(info) = self.immich.get_asset_info(immich_asset_id).await? {
                    let asset_rec = AssetRecord {
                        immich_asset_id: info.id.clone(),
                        raw_sha1: if info.raw_sha1.is_empty() {
                            norm_sha1.clone()
                        } else {
                            info.raw_sha1
                        },
                        media_type: info.media_type,
                        mime_type: info.mime_type,
                        original_filename: info.original_filename,
                        file_size: if info.file_size > 0 {
                            info.file_size
                        } else {
                            item.file_size
                        },
                        canonical_taken_at: info.taken_at,
                        tz_offset_seconds: info.tz_offset_seconds,
                        exif_status: info.exif_status,
                        global_status: info.global_status,
                        live_photo_video_id: info.live_photo_video_id,
                        album_name: info.album_name,
                        updated_at: now,
                    };
                    let gs = asset_rec.global_status;
                    let store = self.store.clone();
                    tokio::task::spawn_blocking(move || store.upsert_asset(&asset_rec))
                        .await
                        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;
                    gs
                } else {
                    existing
                        .map(|a| a.global_status)
                        .unwrap_or(GlobalStatus::Active)
                };

                let rec = DeviceAssetRecord {
                    device_id: req.device_id.clone(),
                    local_id: item.local_id.clone(),
                    immich_asset_id: immich_asset_id.clone(),
                    local_sha1: norm_sha1,
                    file_size: item.file_size,
                    modified_at: item.modified_at,
                    origin: AssetOrigin::Linked,
                    state: DeviceAssetState::Present,
                    last_seen_at: now,
                };
                let store = self.store.clone();
                tokio::task::spawn_blocking(move || store.upsert_device_asset(&rec))
                    .await
                    .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

                linked.push(LinkedItem {
                    local_id: item.local_id,
                    immich_asset_id: immich_asset_id.clone(),
                    global_status,
                });
            } else {
                missing_local_ids.push(item.local_id);
            }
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
    ) -> AppResult<UploadResponse> {
        let now = Utc::now().timestamp();
        let norm_sha1 = raw_sha1.to_lowercase();
        let clean_album = album_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        // Check hash alias first (prevents resurrecting archived assets or double-uploading patched files)
        let alias_hit = {
            let store = self.store.clone();
            let sha = norm_sha1.clone();
            tokio::task::spawn_blocking(move || store.lookup_asset_by_sha1(&sha))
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

            let (taken_at, tz_offset, exif_status) = existing
                .map(|a| (a.canonical_taken_at, a.tz_offset_seconds, a.exif_status))
                .unwrap_or((
                    device_taken_at,
                    self.config.default_tz_offset_seconds,
                    ExifStatus::Ok,
                ));

            return Ok(UploadResponse {
                immich_asset_id: existing_id,
                raw_sha1: norm_sha1,
                canonical_taken_at: taken_at,
                tz_offset_seconds: tz_offset,
                exif_status,
                duplicate: true,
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
            )
            .await?;

        if let Some(ref album) = clean_album {
            if let Err(e) = self.immich.ensure_album_and_add_asset(album, &outcome.id).await {
                tracing::warn!("failed to add uploaded asset {} to Immich album '{}': {}", outcome.id, album, e);
            }
        }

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
            global_status: GlobalStatus::Active,
            live_photo_video_id: None,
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
        tokio::task::spawn_blocking(move || -> AppResult<()> {
            store.upsert_asset(&asset_rec)?;
            store.upsert_device_asset(&dev_rec)?;
            Ok(())
        })
        .await
        .map_err(|e| AppError::Internal(format!("join error: {e}")))??;

        Ok(UploadResponse {
            immich_asset_id: outcome.id,
            raw_sha1: norm_sha1,
            canonical_taken_at: norm_time.canonical_taken_at,
            tz_offset_seconds: norm_time.tz_offset_seconds,
            exif_status: norm_time.exif_status,
            duplicate: outcome.duplicate,
        })
    }

    pub async fn pull_batch(&self, query: PullBatchQuery) -> AppResult<PullBatchResponse> {
        let store = self.store.clone();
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
}
