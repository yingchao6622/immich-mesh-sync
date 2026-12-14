use crate::immich::ReviewMetadata;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;

use crate::error::{AppError, AppResult};
use crate::models::{
    DedupAlbumFilter, DedupAlbumRef, DedupAssetItem, DedupExecuteRequest, DedupFilters, DedupGroup,
    DedupJobStatus, DedupPreview, DedupProtection, DedupRule, DedupScanQuery, DedupScanResponse,
    DedupScanSummary, DedupTime, ExifStatus, GlobalStatus, MediaType, TimeFixApplyItem,
    TimeFixApplyRequest, TimeFixBulkApplyRequest, TimeFixBulkJobStatus, TimeFixScanQuery,
};
use crate::store::DedupAssetRow;

use super::SyncEngine;

pub(crate) mod audit;
mod audit_body;
mod diagnostics;
use diagnostics::{ScanStats, timed};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Control {
    Run,
    Pause,
    Cancel,
}

#[derive(Clone)]
pub(in crate::syncengine) struct Sources {
    at: i64,
    duplicates: Arc<Vec<crate::immich::ImmichDuplicateGroup>>,
    albums: Arc<HashMap<String, Vec<DedupAlbumRef>>>,
}

struct ScanInput {
    reused_sources: bool,
    started: std::time::Instant,
    stats: ScanStats,
    now: i64,
    immich_dups: Arc<Vec<crate::immich::ImmichDuplicateGroup>>,
    album_map: Arc<HashMap<String, Vec<DedupAlbumRef>>>,
    db_rows: Vec<DedupAssetRow>,
    priority: String,
}

#[derive(Debug)]
struct FilterIndex {
    filters: DedupFilters,
    positions: Vec<usize>,
    protected: usize,
    conflicts: usize,
    isolated: usize,
    bytes: i64,
}

#[derive(Debug)]
pub(crate) struct DedupScanCache {
    last_filter: std::sync::Mutex<Option<Arc<FilterIndex>>>,
    pub id: String,
    pub scanned_at: i64,
    pub summary: DedupScanSummary,
    diagnostics: diagnostics::Diagnostics,
    pub groups: Vec<DedupGroup>,
}

#[derive(Debug, Clone)]
struct CandidateMeta {
    id: String,
    original_filename: String,
    media_type: MediaType,
    file_size: i64,
    width: u32,
    height: u32,
    taken_at: i64,
    tz_offset_seconds: i32,
    exif_status: ExifStatus,
    albums: Vec<DedupAlbumRef>,
    has_time_anomaly: bool,
    time_confidence: u8,
    review: ReviewMetadata,
    live: bool,
}

fn is_generic_short_counter_filename(lower: &str) -> bool {
    let stem = lower.rsplit_once('.').map(|(s, _)| s).unwrap_or(lower);
    // e.g. img_0001, dsc0001, dsc_1234, p0001234 (short sequential camera counter with <= 12 chars)
    stem.len() <= 12
        && (stem.starts_with("img_")
            || stem.starts_with("dsc_")
            || stem.starts_with("dsc")
            || stem.starts_with("p10")
            || stem.starts_with("sam_"))
}

fn sizes_close_for_global_t2(lower_name: &str, a: i64, b: i64) -> bool {
    if a <= 0 || b <= 0 {
        return false;
    }
    if is_generic_short_counter_filename(lower_name) {
        return a == b;
    }
    let diff = (a - b).abs();
    let max_sz = a.max(b);
    let tolerance = 4096i64.max(max_sz / 200); // within 0.5% or 4 KiB
    diff <= tolerance
}

fn assess_time(
    filename: &str,
    taken_at: i64,
    exif_status: ExifStatus,
    tz_explicit: Option<i32>,
    default_tz: i32,
    now: i64,
) -> (bool, u8) {
    if taken_at < 631_152_000 || taken_at > now + 86_400 {
        return (true, 0);
    }
    if exif_status == ExifStatus::VideoTzShifted {
        return (true, 0);
    }
    let fn_tz = match (exif_status, tz_explicit) {
        (ExifStatus::Ok, Some(explicit)) => explicit,
        _ => default_tz,
    };
    if let Some(m) = crate::exifnorm::parse_filename_timestamp_with_rule(filename, fn_tz, now)
        && !m.is_export_time
    {
        let delta = m.timestamp - taken_at;
        let is_exact_tz_shift = default_tz != 0
            && (delta.abs() - i64::from(default_tz.abs())).abs() <= 300;
        if delta <= -3600 || is_exact_tz_shift {
            return (true, 0);
        }
        if delta.abs() <= 60 {
            return (false, 2);
        }
    }
    (false, 1)
}

const DEFAULT_PRIORITY: &str = "time,exif,resolution,albums";

fn validate_priority(priority: &str) -> AppResult<()> {
    let keys: Vec<_> = priority.split(',').collect();
    if keys.len() != 4 || !DEFAULT_PRIORITY.split(',').all(|k| keys.contains(&k)) {
        return Err(AppError::BadRequest(
            "保留优先级必须包含四项且不重复".into(),
        ));
    }
    Ok(())
}

fn compare_keep(
    a: &CandidateMeta,
    b: &CandidateMeta,
    order: &[&str],
) -> (std::cmp::Ordering, &'static str) {
    let pixels = |m: &CandidateMeta| u64::from(m.width) * u64::from(m.height);
    let exif = |m: &CandidateMeta| (m.exif_status == ExifStatus::Ok, m.review.exif_fields);
    for key in order {
        let result = match *key {
            "time" => (b.time_confidence.cmp(&a.time_confidence), "time_confidence"),
            "exif" => (exif(b).cmp(&exif(a)), "exif_fields"),
            "resolution" => (pixels(b).cmp(&pixels(a)), "resolution"),
            "albums" => (b.albums.len().cmp(&a.albums.len()), "album_count"),
            _ => unreachable!("validated priority"),
        };
        if !result.0.is_eq() {
            return result;
        }
    }
    if a.time_confidence > 0 && a.taken_at != b.taken_at {
        return (a.taken_at.cmp(&b.taken_at), "earlier_time");
    }
    (a.id.cmp(&b.id), "id_tiebreak")
}

fn build_dedup_group(
    rule: DedupRule,
    mut members: Vec<CandidateMeta>,
    order: &[&str],
) -> Option<DedupGroup> {
    if members.len() < 2 {
        return None;
    }

    let (tier, match_reason) = match rule {
        DedupRule::Original => ("T0", "原始文件 SHA-1 一致"),
        DedupRule::Payload => ("T1", "图像数据相同，请核对拍摄时间和编辑记录"),
        DedupRule::ImmichName => ("T2", "Immich 认为可能重复，文件名也相同"),
        DedupRule::LibraryName => ("T2", "文件名相同，大小相近"),
        DedupRule::Similar => ("T3", "画面相似，拍摄时间和分辨率相同"),
    };
    let times = members.iter().map(|m| m.taken_at);
    let time_span_seconds = times.clone().max()?.abs_diff(times.min()?);

    members.sort_by(|a, b| compare_keep(a, b, order).0);
    let conflicts = ReviewMetadata::conflicts(members.iter().map(|m| &m.review));
    let metadata_complete = members.iter().all(|m| m.review.complete());
    let protected = members.iter().any(|m| m.live);
    let reasons: Vec<_> = (0..members.len())
        .map(|i| compare_keep(&members[0], &members[i.max(1)], order).1)
        .collect();

    let media_type = members[0].media_type;
    let keep_id = members[0].id.clone();
    let keep_album_ids: HashSet<&str> = members[0].albums.iter().map(|a| a.id.as_str()).collect();

    let mut albums_to_migrate_map: BTreeMap<String, DedupAlbumRef> = BTreeMap::new();
    let mut trash_asset_ids = Vec::with_capacity(members.len() - 1);
    let mut reclaimable_bytes = 0i64;

    for m in members.iter().skip(1) {
        trash_asset_ids.push(m.id.clone());
        reclaimable_bytes += m.file_size.max(0);
        for alb in &m.albums {
            if !keep_album_ids.contains(alb.id.as_str()) {
                albums_to_migrate_map
                    .entry(alb.id.clone())
                    .or_insert_with(|| alb.clone());
            }
        }
    }

    let items: Vec<DedupAssetItem> = members
        .into_iter()
        .enumerate()
        .map(|(idx, m)| {
            let keep = idx == 0;
            let code = reasons[idx];
            let reason = match code {
                "time_confidence" => "时间可信度更高",
                "exif_fields" => "相机记录更完整",
                "resolution" => "像素更多",
                "album_count" => "加入的相册更多，不能据此判断原件",
                "earlier_time" => "同分，拍摄时间更早",
                _ => "条件相同，无法判断哪张是原件",
            };
            let decision_reason = if code == "id_tiebreak" {
                reason.to_owned()
            } else if keep {
                format!("建议保留 · {reason}")
            } else {
                format!("保留另一份的原因 · {reason}")
            };
            DedupAssetItem {
                expected: None,
                evidence: None,
                reason_code: code.into(),
                time_confidence: m.time_confidence,
                exif_fields: m.review.exif_fields,
                immich_asset_id: m.id,
                original_filename: m.original_filename,
                media_type: m.media_type,
                file_size: m.file_size,
                width: m.width,
                height: m.height,
                taken_at: m.taken_at,
                tz_offset_seconds: m.tz_offset_seconds,
                exif_status: m.exif_status,
                albums: m.albums,
                has_time_anomaly: m.has_time_anomaly,
                keep,
                decision_reason,
            }
        })
        .collect();

    use sha1::{Digest, Sha1};
    let mut ids: Vec<_> = items.iter().map(|m| m.immich_asset_id.as_str()).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return None;
    }
    let group_id = format!("{tier}-{}", hex::encode(Sha1::digest(ids.join("\0"))));
    Some(DedupGroup {
        manual_reason: None,
        retry_limit: false,
        grade: String::new(),
        audit: String::new(),
        differences: vec![],
        protected,
        conflicts,
        metadata_complete,
        group_id,
        tier: tier.to_string(),
        rule,
        time_span_seconds,
        match_reason: match_reason.to_string(),
        media_type,
        keep_asset_id: keep_id,
        trash_asset_ids,
        reclaimable_bytes,
        albums_to_migrate: albums_to_migrate_map.into_values().collect(),
        items,
    })
}

fn filter_positions(groups: &[DedupGroup], filters: &DedupFilters) -> Vec<usize> {
    let tier_norm = filters
        .tier
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != "ALL");
    let media_norm = filters
        .media_type
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != "ALL");
    let q_norm = filters
        .q
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    groups
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            if filters.grade.as_ref().is_some_and(|v| v != &g.grade) {
                return false;
            }
            if let Some(kind) = filters.evidence.as_deref() {
                let hit = match kind {
                    "id" => g.items[0].reason_code == "id_tiebreak",
                    "anomaly" => g.items.iter().all(|m| m.has_time_anomaly),
                    "rewrite" => g
                        .items
                        .iter()
                        .any(|m| m.evidence.as_ref().is_some_and(|e| e.xmp_bytes == 2858)),
                    "xmp_diff" => g
                        .differences
                        .iter()
                        .any(|k| k == "XMP 内容" || k == "XMP 长度"),
                    "shift_8h" => diagnostics::time_bin(g) == "shift_8h",
                    "pending" => g.audit == "pending",
                    "failed" => audit::failed(g) && audit::outcome(&g.audit) != "protected_media",
                    "over_limit" | "protected_media" | "unavailable" | "unsupported" | "invalid" => {
                        g.tier == "T1" && audit::outcome(&g.audit) == kind
                    }
                    "jpeg_mpf" | "jpeg_trailer" => g.audit == kind,
                    "trusted" | "uncertain" | "conflict" | "assumed" | "filename" => g
                        .items
                        .iter()
                        .any(|m| m.evidence.as_ref().is_some_and(|e| e.confidence == kind)),
                    _ => false,
                };
                if !hit {
                    return false;
                }
            }
            if let Some(ref t) = tier_norm
                && g.tier != *t
            {
                return false;
            }
            if let Some(ref m) = media_norm
                && g.media_type.as_str() != m
            {
                return false;
            }
            if let Some(size) = &filters.group_size
                && (g.items.len() >= 10) != matches!(size, crate::models::DedupSize::Large)
            {
                return false;
            }
            if filters.rule.is_some_and(|rule| rule != g.rule) {
                return false;
            }
            if let Some(time) = &filters.time {
                let matches = match time {
                    DedupTime::Shift8h => diagnostics::time_bin(g) == "shift_8h",
                    DedupTime::Same => g.time_span_seconds == 0,
                    DedupTime::Anomaly => g.items.iter().any(|m| m.has_time_anomaly),
                };
                if !matches {
                    return false;
                }
            }
            if let Some(albums) = &filters.albums {
                let matches = match albums {
                    DedupAlbumFilter::Migrate => !g.albums_to_migrate.is_empty(),
                    DedupAlbumFilter::NoMigration => g.albums_to_migrate.is_empty(),
                    DedupAlbumFilter::None => g.items.iter().all(|m| m.albums.is_empty()),
                };
                if !matches {
                    return false;
                }
            }
            if let Some(protection) = &filters.protection
                && !match protection {
                    DedupProtection::Protected => g.protected,
                    DedupProtection::Conflict => !g.conflicts.is_empty(),
                    DedupProtection::Selectable => g.grade != "X",
                }
            {
                return false;
            }
            if let Some(ref qv) = q_norm {
                let hit = g.items.iter().any(|it| {
                    it.original_filename.to_ascii_lowercase().contains(qv)
                        || it
                            .albums
                            .iter()
                            .any(|a| a.name.to_ascii_lowercase().contains(qv))
                });
                if !hit {
                    return false;
                }
            }
            true
        })
        .map(|(i, _)| i)
        .collect()
}

impl DedupScanCache {
    // Bound memory to one set of positions per snapshot. No asset copies on page changes.
    fn index(&self, filters: &DedupFilters) -> (Arc<FilterIndex>, bool) {
        if let Ok(slot) = self.last_filter.lock()
            && let Some(index) = slot.as_ref()
            && index.filters == *filters
        {
            return (index.clone(), true);
        }
        let mut index = FilterIndex {
            filters: filters.clone(),
            positions: filter_positions(&self.groups, filters),
            protected: 0,
            conflicts: 0,
            isolated: 0,
            bytes: 0,
        };
        for &pos in &index.positions {
            let g = &self.groups[pos];
            index.isolated += usize::from(g.grade == "X" && !g.protected && g.conflicts.is_empty());
            index.protected += usize::from(g.protected);
            index.conflicts += usize::from(!g.protected && !g.conflicts.is_empty());
            index.bytes += g.reclaimable_bytes;
        }
        let index = Arc::new(index);
        if let Ok(mut slot) = self.last_filter.lock() {
            *slot = Some(index.clone());
        }
        (index, false)
    }
}

fn summarize_dedup_groups(
    groups: &[DedupGroup],
    mut summary: DedupScanSummary,
) -> DedupScanSummary {
    summary.total_groups = groups.len();
    for g in groups {
        *summary.rule_counts.entry(g.rule).or_default() += 1;
        *summary.grades.entry(g.grade.clone()).or_default() += 1;
        if g.tier == "T1" {
            summary.retryable_over_limit += usize::from(g.retry_limit);
            *summary.audits.entry(g.audit.clone()).or_default() += 1;
        }
        summary.conflict_groups += usize::from(!g.conflicts.is_empty());
        summary.large_t1_groups += usize::from(g.tier == "T1" && g.items.len() >= 10);
        summary.total_trash_candidates += g.trash_asset_ids.len();
        summary.reclaimable_bytes += g.reclaimable_bytes;
        match g.tier.as_str() {
            "T0" => summary.t0_groups += 1,
            "T1" => summary.t1_groups += 1,
            "T2" => summary.t2_groups += 1,
            "T3" => summary.t3_groups += 1,
            _ => {}
        }
    }
    summary
}

impl SyncEngine {
    /// Scan for high-confidence duplicate groups across T1 (pixel SHA-1), T2 (exact filename + size /
    /// Immich duplicate group), and T3 (Immich AI + exact second + resolution).
    /// Caches the scan snapshot in memory so pagination and filtering are instant.
    pub async fn scan_dedup_candidates(
        self: &Arc<Self>,
        query: DedupScanQuery,
    ) -> AppResult<DedupScanResponse> {
        let request = std::time::Instant::now();
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        if self.audit_running() {
            return Err(AppError::Conflict("后台原图复核运行中，请暂停后刷新".into()));
        }
        let priority = query.priority.as_deref().unwrap_or(DEFAULT_PRIORITY);
        validate_priority(priority)?;
        let refresh = query.refresh.unwrap_or(false);
        if refresh {
            self.audit.sources.lock().unwrap().take();
            self.dedup_cache
                .write()
                .map_err(|_| AppError::Internal("cache lock".into()))?
                .take();
        }
        let cache = if !refresh {
            self.dedup_cache
                .read()
                .ok()
                .and_then(|g| g.clone())
                .filter(|c| {
                    c.summary.priority == priority && Utc::now().timestamp() - c.scanned_at <= 900
                })
        } else {
            None
        };

        let cache_lookup_us = request.elapsed().as_micros() as u64;
        let cache_hit = cache.is_some();
        let cache = match cache {
            Some(c) => c,
            None => {
                struct Progress<'a>(&'a std::sync::atomic::AtomicUsize);
                impl Drop for Progress<'_> {
                    fn drop(&mut self) {
                        self.0.store(0, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                let _progress = Progress(&self.audit.phase);
                self.audit
                    .phase
                    .store(1, std::sync::atomic::Ordering::Relaxed);
                let fresh = Arc::new(self.compute_dedup_scan_cache(priority).await?);
                if let Ok(mut guard) = self.dedup_cache.write() {
                    *guard = Some(fresh.clone());
                }
                fresh
            }
        };

        let filtering = std::time::Instant::now();
        let (index, filter_cache_hit) = cache.index(&query.filters);
        let total_matched = index.positions.len();
        let limit = query.limit.unwrap_or(30).clamp(1, 200);
        let offset = query.offset.unwrap_or(0);
        let items = index
            .positions
            .iter()
            .skip(offset)
            .take(limit)
            .map(|&i| cache.groups[i].clone())
            .collect();

        Ok(DedupScanResponse {
            filter_cache_hit,
            scan_id: cache.id.clone(),
            summary: cache.summary.clone(),
            cache_hit,
            cache_lookup_us,
            filter_us: filtering.elapsed().as_micros() as u64,
            handler_us: request.elapsed().as_micros() as u64,
            matched_bytes: index.bytes,
            protected_matched: index.protected,
            conflict_matched: index.conflicts,
            isolated_matched: index.isolated,
            total_matched,
            items,
        })
    }

    async fn compute_dedup_scan_cache(
        self: &Arc<Self>,
        priority: &str,
    ) -> AppResult<DedupScanCache> {
        let started = std::time::Instant::now();
        let now = Utc::now().timestamp();

        let store = self.store.clone();
        let mut stats = ScanStats::default();
        let sources = self
            .audit
            .sources
            .lock()
            .unwrap()
            .take()
            .filter(|s| now - s.at < 120);
        let reused_sources = sources.is_some();
        let ((immich_dups, dup_ms), (album_map, albums_ms), (db_rows_res, sqlite_ms)) = tokio::join!(
            timed(async {
                match &sources {
                    Some(s) => Ok(s.duplicates.clone()),
                    None => self.immich.fetch_duplicates().await.map(Arc::new),
                }
            }),
            timed(async {
                match &sources {
                    Some(s) => Ok(s.albums.clone()),
                    None => self
                        .immich
                        .fetch_full_asset_albums_map()
                        .await
                        .map(Arc::new),
                }
            }),
            timed(async {
                tokio::task::spawn_blocking(move || store.list_active_assets_for_dedup()).await
            }),
        );
        stats.ms.insert("immich_duplicates", dup_ms);
        stats.ms.insert("immich_albums", albums_ms);
        stats.ms.insert("sqlite", sqlite_ms);
        stats
            .ms
            .insert("parallel_read", started.elapsed().as_millis() as u64);

        let immich_dups = immich_dups?;
        let album_map = album_map?;
        let db_rows = db_rows_res
            .map_err(|e| AppError::Internal(format!("dedup sqlite join error: {e}")))??;

        let at = sources.map_or(now, |s| s.at);
        *self.audit.sources.lock().unwrap() = Some(Sources {
            at,
            duplicates: immich_dups.clone(),
            albums: album_map.clone(),
        });
        if !reused_sources {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                if let Some(engine) = weak.upgrade() {
                    let mut cache = engine.audit.sources.lock().unwrap();
                    if cache.as_ref().is_some_and(|s| s.at == at) {
                        cache.take();
                    }
                }
            });
        }
        self.audit
            .phase
            .store(2, std::sync::atomic::Ordering::Relaxed);
        let input = ScanInput {
            reused_sources,
            started,
            stats,
            now,
            immich_dups,
            album_map,
            db_rows,
            priority: priority.into(),
        };
        let engine = self.clone();
        tokio::task::spawn_blocking(move || engine.build_snapshot(input))
            .await
            .map_err(|e| AppError::Internal(format!("dedup snapshot: {e}")))?
    }

    fn build_snapshot(&self, input: ScanInput) -> AppResult<DedupScanCache> {
        let ScanInput {
            reused_sources,
            started,
            mut stats,
            now,
            immich_dups,
            album_map,
            db_rows,
            priority,
        } = input;
        let default_tz = self.config.default_tz_offset_seconds;
        let mut phase = std::time::Instant::now();
        let immich_raw_groups = immich_dups.len();
        let indexed_assets = db_rows.len();
        let mut db_by_id: HashMap<String, DedupAssetRow> = HashMap::with_capacity(db_rows.len());
        for row in db_rows {
            db_by_id.insert(row.immich_asset_id.clone(), row);
        }

        let details: HashMap<_, _> = immich_dups
            .iter()
            .flat_map(|g| &g.assets)
            .map(|a| (a.id.as_str(), a))
            .collect();
        let make_meta_from_db = |row: &DedupAssetRow| -> CandidateMeta {
            let detail = details.get(row.immich_asset_id.as_str());
            let (width, height) = detail.map_or((0, 0), |a| (a.width, a.height));
            let albums = album_map
                .get(&row.immich_asset_id)
                .cloned()
                .unwrap_or_default();
            let (has_time_anomaly, time_confidence) = assess_time(
                &row.original_filename,
                row.canonical_taken_at,
                row.exif_status,
                row.tz_offset_explicit.filter(|_| row.tz_recorded),
                default_tz,
                now,
            );
            CandidateMeta {
                review: detail.map(|a| a.review.clone()).unwrap_or_default(),
                live: detail.is_some_and(|a| a.live),
                time_confidence,
                id: row.immich_asset_id.clone(),
                original_filename: row.original_filename.clone(),
                media_type: row.media_type,
                file_size: row.file_size,
                width,
                height,
                taken_at: row.canonical_taken_at,
                tz_offset_seconds: row.tz_offset_explicit.unwrap_or(default_tz),
                exif_status: row.exif_status,
                albums,
                has_time_anomaly,
            }
        };

        let make_meta_from_immich =
            |a: &crate::immich::ImmichDuplicateAsset| -> CandidateMeta {
                let db_row = db_by_id.get(&a.id);
                let file_size = if a.file_size > 0 {
                    a.file_size
                } else {
                    db_row.map(|r| r.file_size).unwrap_or(0)
                };
                let taken_at = if a.taken_at > 0 {
                    a.taken_at
                } else {
                    db_row.map(|r| r.canonical_taken_at).unwrap_or(0)
                };
                let tz_explicit = a
                    .tz_offset_seconds
                    .or_else(|| db_row.and_then(|r| r.tz_offset_explicit));
                let exif_status = db_row.map(|r| r.exif_status).unwrap_or(a.exif_status);
                let albums = album_map.get(&a.id).cloned().unwrap_or_default();
                let (has_time_anomaly, time_confidence) = assess_time(
                    &a.original_filename,
                    taken_at,
                    exif_status,
                    a.tz_offset_seconds.or_else(|| {
                        db_row.filter(|r| r.tz_recorded).and_then(|r| r.tz_offset_explicit)
                    }),
                    default_tz,
                    now,
                );
                CandidateMeta {
                    review: a.review.clone(),
                    live: a.live,
                    time_confidence,
                    id: a.id.clone(),
                    original_filename: a.original_filename.clone(),
                    media_type: a.media_type,
                    file_size,
                    width: a.width,
                    height: a.height,
                    taken_at,
                    tz_offset_seconds: tz_explicit.unwrap_or(default_tz),
                    exif_status,
                    albums,
                    has_time_anomaly,
                }
            };

        let order: Vec<_> = priority.split(',').collect();
        let build = |rule, members| build_dedup_group(rule, members, &order);
        let mut claimed = HashMap::<String, DedupRule>::new();
        let mut groups: Vec<DedupGroup> = Vec::new();
        stats.finish("prepare", &mut phase);
        let mut exact = HashMap::new();
        for row in db_by_id.values() {
            if row.raw_sha1.len() == 40 && row.raw_sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
                exact
                    .entry((row.media_type, &row.raw_sha1))
                    .or_insert_with(Vec::new)
                    .push(row);
            }
        }
        for bucket in exact.into_values().filter(|b| b.len() > 1) {
            if let Some(g) = build(
                DedupRule::Original,
                bucket.into_iter().map(&make_meta_from_db).collect(),
            ) {
                claimed.extend(
                    g.items
                        .iter()
                        .map(|it| (it.immich_asset_id.clone(), g.rule)),
                );
                groups.push(g);
            }
        }

        // ------------------------------------------------------------------
        // Tier 1 (T1): Matching payload SHA-1 requires manual metadata review
        // ------------------------------------------------------------------
        stats.finish("t0", &mut phase);
        let mut by_payload: HashMap<(MediaType, String), Vec<&DedupAssetRow>> = HashMap::new();
        for row in db_by_id.values() {
            if !claimed.contains_key(&row.immich_asset_id)
                && let Some(ref psha) = row.payload_sha1
                && !psha.is_empty()
                && !psha.starts_with("SKIP:")
            {
                by_payload
                    .entry((row.media_type, psha.clone()))
                    .or_default()
                    .push(row);
            }
        }
        for ((_, _), bucket) in by_payload {
            if bucket.len() < 2 {
                continue;
            }
            let members: Vec<CandidateMeta> = bucket.into_iter().map(&make_meta_from_db).collect();
            if let Some(g) = build(DedupRule::Payload, members) {
                for it in &g.items {
                    claimed.insert(it.immich_asset_id.clone(), g.rule);
                }
                groups.push(g);
            }
        }

        // ------------------------------------------------------------------
        // Tier 2a & Tier 3 from Immich GET /api/duplicates
        // ------------------------------------------------------------------
        stats.finish("t1", &mut phase);
        let mut skipped_ai_groups = 0usize;
        for raw_g in immich_dups.iter() {
            let mut produced_in_group = false;
            let mut available = 0;
            let mut t1_members = 0;
            let mut comparable = 0;

            // T2a: exact same originalFileName + media_type inside an Immich duplicate group
            let mut by_name: HashMap<(MediaType, String), Vec<CandidateMeta>> = HashMap::new();
            let mut remaining_for_t3: Vec<CandidateMeta> = Vec::new();

            for a in &raw_g.assets {
                if let Some(rule) = claimed.get(&a.id) {
                    t1_members += usize::from(*rule == DedupRule::Payload);
                    continue;
                }
                available += 1;
                let meta = make_meta_from_immich(a);
                let lower_fn = meta.original_filename.trim().to_ascii_lowercase();
                if !lower_fn.is_empty() {
                    by_name
                        .entry((meta.media_type, lower_fn))
                        .or_default()
                        .push(meta);
                } else {
                    remaining_for_t3.push(meta);
                }
            }

            for ((_, _), bucket) in by_name {
                if bucket.len() >= 2 {
                    if let Some(g) = build(DedupRule::ImmichName, bucket) {
                        for it in &g.items {
                            claimed.insert(it.immich_asset_id.clone(), g.rule);
                        }
                        groups.push(g);
                        produced_in_group = true;
                    }
                } else {
                    remaining_for_t3.extend(bucket);
                }
            }

            // T3: AI duplicate group + exact same second taken_at + exact same resolution
            // Filters out visually similar screenshots taken seconds or days apart!
            let mut by_sec_res: HashMap<(MediaType, i64, u32, u32), Vec<CandidateMeta>> =
                HashMap::new();
            for m in remaining_for_t3 {
                if claimed.contains_key(&m.id) {
                    continue;
                }
                if m.taken_at >= 631_152_000 && m.width > 0 && m.height > 0 {
                    comparable += 1;
                    by_sec_res
                        .entry((m.media_type, m.taken_at, m.width, m.height))
                        .or_default()
                        .push(m);
                }
            }
            for ((_, _, _, _), bucket) in by_sec_res {
                if bucket.len() >= 2
                    && let Some(g) = build(DedupRule::Similar, bucket)
                {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone(), g.rule);
                    }
                    groups.push(g);
                    produced_in_group = true;
                }
            }

            if !produced_in_group {
                skipped_ai_groups += 1;
                let reason = if available < 2 {
                    if t1_members == raw_g.assets.len() {
                        "all_in_t1"
                    } else {
                        "already_grouped"
                    }
                } else if comparable < 2 {
                    "insufficient_metadata"
                } else {
                    "no_rule_match"
                };
                *stats.skipped.entry(reason).or_default() += 1;
            }
        }

        // ------------------------------------------------------------------
        // Tier 2b: Global SQLite exact filename + close file_size match
        // Catches duplicate videos (e.g. 423 MiB MP4) and files Immich AI missed!
        // ------------------------------------------------------------------
        stats.finish("immich_t2_t3", &mut phase);
        let mut global_by_name: HashMap<(MediaType, String), Vec<&DedupAssetRow>> = HashMap::new();
        for row in db_by_id.values() {
            if claimed.contains_key(&row.immich_asset_id) || row.file_size <= 0 {
                continue;
            }
            let lower_fn = row.original_filename.trim().to_ascii_lowercase();
            if lower_fn.is_empty() {
                continue;
            }
            global_by_name
                .entry((row.media_type, lower_fn))
                .or_default()
                .push(row);
        }

        for ((_, lower_fn), mut bucket) in global_by_name {
            if bucket.len() < 2 {
                continue;
            }
            // Cluster by file_size proximity (within 0.5% or 4 KiB; exact bytes for short IMG_xxxx)
            bucket.sort_by_key(|r| r.file_size);
            let mut cluster: Vec<&DedupAssetRow> = Vec::new();
            for row in bucket {
                if let Some(first) = cluster.first()
                    && !sizes_close_for_global_t2(&lower_fn, first.file_size, row.file_size)
                {
                    if cluster.len() >= 2 {
                        let members: Vec<CandidateMeta> =
                            cluster.iter().map(|r| make_meta_from_db(r)).collect();
                        if let Some(g) = build(DedupRule::LibraryName, members) {
                            for it in &g.items {
                                claimed.insert(it.immich_asset_id.clone(), g.rule);
                            }
                            groups.push(g);
                        }
                    }
                    cluster.clear();
                }
                cluster.push(row);
            }
            if cluster.len() >= 2 {
                let members: Vec<CandidateMeta> =
                    cluster.iter().map(|r| make_meta_from_db(r)).collect();
                if let Some(g) = build(DedupRule::LibraryName, members) {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone(), g.rule);
                    }
                    groups.push(g);
                }
            }
        }

        // The final sort and diagnostics only use the compact groups and local index.
        drop(claimed);
        drop(details);
        drop(immich_dups);
        drop(album_map);
        stats.finish("library_t2", &mut phase);
        let ignored = self.store.ignored_dedup_groups()?;
        let before_ignore = groups.len();
        groups.retain(|g| !ignored.contains(&g.group_id));
        stats.ignored = before_ignore - groups.len();

        // Sort largest reclaimable space first so huge duplicate videos show up right at the top!
        groups.sort_by(|a, b| {
            b.reclaimable_bytes
                .cmp(&a.reclaimable_bytes)
                .then_with(|| b.trash_asset_ids.len().cmp(&a.trash_asset_ids.len()))
                .then_with(|| a.group_id.cmp(&b.group_id))
        });

        self.audit
            .phase
            .store(3, std::sync::atomic::Ordering::Relaxed);
        let saved = self.store.original_audits()?;
        for g in &mut groups {
            g.protected |= g.items.iter().any(|i| {
                db_by_id
                    .get(&i.immich_asset_id)
                    .is_some_and(|r| r.live_photo_video_id.is_some())
            });
            audit::classify(g, &db_by_id, &saved, default_tz, self.config.audit_max_mib);
        }
        stats.finish("sort_and_protect", &mut phase);
        let diagnostics = diagnostics::collect(&groups, &db_by_id, stats);
        let scanned_at = Utc::now().timestamp();
        let scan_ms = started.elapsed().as_millis() as u64;
        let summary = summarize_dedup_groups(
            &groups,
            DedupScanSummary {
                audit_max_mib: self.config.audit_max_mib,
                reused_sources,
                priority,
                scanned_at,
                indexed_assets,
                scan_ms,
                immich_raw_groups,
                immich_skipped_false_positive_groups: skipped_ai_groups,
                default_tz_offset_seconds: default_tz,
                ..Default::default()
            },
        );
        self.record_info(format!(
            "去重扫描完成 indexed={indexed_assets} immich={immich_raw_groups} skipped={skipped_ai_groups} groups={} t0={} t1={} t2={} t3={} elapsed_ms={scan_ms}",
            groups.len(), summary.t0_groups, summary.t1_groups, summary.t2_groups, summary.t3_groups
        ));
        Ok(DedupScanCache {
            last_filter: std::sync::Mutex::new(None),
            id: super::operation_id("scan"),
            scanned_at,
            summary,
            diagnostics,
            groups,
        })
    }

    pub fn ignore_dedup_group(&self, scan_id: Option<&str>, id: &str, ignored: bool) -> AppResult<()> {
        let _guard = self.maintenance_lock.try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let mut cache = self.dedup_cache.write()
            .map_err(|_| AppError::Internal("cache lock".into()))?;
        if ignored && !cache.as_ref().is_some_and(|c| {
            Some(c.id.as_str()) == scan_id && Utc::now().timestamp() - c.scanned_at <= 900
                && c.groups.iter().any(|g| g.group_id == id)
        }) {
            return Err(AppError::Conflict("分组已变化，请重新扫描".into()));
        }
        self.store.set_dedup_ignored(id, ignored)?;
        cache.take();
        Ok(())
    }

    pub fn control_dedup(&self, scan_id: &str, action: &str) -> AppResult<DedupJobStatus> {
        let mut status = self
            .dedup_job_status
            .write()
            .map_err(|_| AppError::Internal("job lock".into()))?;
        if !status.running || status.cancelled || status.scan_id.as_deref() != Some(scan_id) {
            return Err(AppError::Conflict("去重任务已改变或结束".into()));
        }
        let command = match action {
            "pause" => Control::Pause,
            "resume" => Control::Run,
            "cancel" => Control::Cancel,
            _ => return Err(AppError::BadRequest("无效的去重操作".into())),
        };
        status.cancelled = command == Control::Cancel;
        status.paused = command == Control::Pause;
        self.dedup_control.send_replace(command);
        Ok(status.clone())
    }

    pub fn dedup_job_status(&self) -> DedupJobStatus {
        self.dedup_job_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn preview_dedup(&self, req: DedupExecuteRequest) -> AppResult<DedupPreview> {
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        Ok(self.plan_dedup(&req, true)?.0)
    }

    // A preview counts blocked candidates but never materializes a cleanup queue.
    fn plan_dedup(
        &self,
        req: &DedupExecuteRequest,
        preview: bool,
    ) -> AppResult<(DedupPreview, Vec<DedupGroup>)> {
        let cache = self
            .dedup_cache
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| {
                AppError::BadRequest("请先执行一次「扫描重复项」预览，再提交清理".to_string())
            })?;

        if req.scan_id.as_ref() != Some(&cache.id)
            || Utc::now().timestamp() - cache.scanned_at > 900
        {
            return Err(AppError::Conflict("去重预览已过期，请重新扫描".into()));
        }
        let id_set: HashSet<&str> = req.group_ids.iter().map(String::as_str).collect();
        if req.apply_all_filtered
            && (!id_set.is_empty() || !req.reviewed_keeps.is_empty() || req.keep_asset_id.is_some())
        {
            return Err(AppError::BadRequest("请分别提交筛选范围或已选分组".into()));
        }
        let mut indices = if req.apply_all_filtered {
            cache.index(&req.filters).0.positions.clone()
        } else {
            cache
                .groups
                .iter()
                .enumerate()
                .filter_map(|(i, g)| id_set.contains(g.group_id.as_str()).then_some(i))
                .collect()
        };
        if indices.is_empty() {
            return Err(AppError::BadRequest("没有可预演的重复分组".into()));
        }
        if !req.apply_all_filtered && indices.len() != req.group_ids.len() {
            return Err(AppError::Conflict("包含未知或重复分组".into()));
        }
        if (req.keep_asset_id.is_some() && (indices.len() != 1 || !req.reviewed_keeps.is_empty()))
            || req
                .reviewed_keeps
                .keys()
                .any(|id| !id_set.contains(id.as_str()))
        {
            return Err(AppError::BadRequest("保留方案与所选分组不一致".into()));
        }
        let scope_total = indices.len();
        let auto = req.apply_all_filtered && req.filters.grade.as_deref() == Some("A");
        if auto || req.batch_size.is_some() {
            if !req.apply_all_filtered || !matches!(req.batch_size, Some(1..=100)) {
                return Err(AppError::BadRequest("按筛选处理每批 1–100 组".into()));
            }
            indices.truncate(req.batch_size.unwrap());
        }
        if !preview
            && req.apply_all_filtered
            && indices.iter().any(|&i| {
                let g = &cache.groups[i];
                if auto { g.grade != "A" } else { g.tier != "T0" }
            })
        {
            return Err(AppError::BadRequest(
                "仅 T0 或预演通过的 A 级可按筛选处理".into(),
            ));
        }
        let mut digest = sha1::Sha1::default();
        use sha1::Digest;
        digest.update(cache.id.as_bytes());
        let mut plan = DedupPreview {
            scope_total,
            matched: indices.len(),
            ..Default::default()
        };
        let mut queue = Vec::new();
        for i in indices {
            let g = &cache.groups[i];
            if auto {
                digest.update(g.group_id.as_bytes());
            }
            *plan.tiers.entry(g.tier.clone()).or_default() += 1;
            if g.protected {
                plan.protected += 1;
                continue;
            }
            if !g.conflicts.is_empty() {
                plan.conflicts += 1;
                continue;
            }
            if g.grade == "X" {
                plan.isolated += 1;
                continue;
            }
            let chosen = req
                .reviewed_keeps
                .get(&g.group_id)
                .or(req.keep_asset_id.as_ref());
            plan.pending_metadata += usize::from(!g.metadata_complete);
            plan.needs_review += usize::from(g.tier != "T0" && !auto && chosen.is_none());
            plan.large_groups += usize::from(g.tier == "T1" && g.items.len() >= 10);
            plan.shift_8h += usize::from(diagnostics::time_bin(g) == "shift_8h");
            let mut group = std::borrow::Cow::Borrowed(g);
            if let Some(id) = chosen {
                let keep = g
                    .items
                    .iter()
                    .find(|m| &m.immich_asset_id == id)
                    .ok_or_else(|| AppError::BadRequest("保留项不在当前组".into()))?;
                let changed = group.to_mut();
                changed.keep_asset_id.clone_from(id);
                changed.trash_asset_ids.clear();
                changed.reclaimable_bytes = 0;
                let mut albums = BTreeMap::new();
                for item in &g.items {
                    if &item.immich_asset_id == id {
                        continue;
                    }
                    changed.trash_asset_ids.push(item.immich_asset_id.clone());
                    changed.reclaimable_bytes += item.file_size.max(0);
                    for a in &item.albums {
                        if !keep.albums.iter().any(|k| k.id == a.id) {
                            albums.insert(&a.id, a.clone());
                        }
                    }
                }
                changed.albums_to_migrate = albums.into_values().collect();
            }
            plan.copies += group.trash_asset_ids.len();
            plan.bytes += group.reclaimable_bytes;
            plan.migrations += group.albums_to_migrate.len();
            if !preview {
                queue.push(group.into_owned());
            }
        }
        let blocked = if plan.protected > 0 {
            Some(AppError::Conflict("实况照片需保留，已阻止清理".into()))
        } else if plan.conflicts > 0 {
            Some(AppError::Conflict("存在元数据冲突，已阻止清理".into()))
        } else if plan.isolated > 0 {
            Some(AppError::Conflict("原图校验未通过，已隔离".into()))
        } else if plan.large_groups > 0 && plan.matched > 1 {
            Some(AppError::BadRequest("T1 大组请单独复核和提交".into()))
        } else if plan.needs_review > 0 {
            Some(AppError::BadRequest("请逐组确认非 T0 候选的保留项".into()))
        } else if !req.migrate_albums && plan.migrations > 0 {
            Some(AppError::Conflict("当前分组需要迁移相册".into()))
        } else {
            None
        };
        plan.executable = blocked.is_none();
        if !preview && let Some(err) = blocked {
            return Err(err);
        }
        if auto && plan.executable {
            let hash = hex::encode(digest.finalize());
            let mut slot = self.audit.preview.lock().unwrap();
            if preview {
                let id = super::operation_id("plan");
                *slot = Some((id.clone(), hash));
                plan.preview_id = Some(id);
            } else if slot
                .take()
                .is_none_or(|(id, h)| Some(id) != req.preview_id || h != hash)
            {
                return Err(AppError::Conflict(
                    "A 级批次已变化，请重新预演并确认".into(),
                ));
            }
        }
        Ok((plan, queue))
    }

    /// Start a background job that:
    /// 1) Migrates all albums from trashed duplicates onto the kept original (if `migrate_albums`),
    /// 2) Soft-deletes duplicate IDs in 500-ID chunks (`DELETE /api/assets`, `force: false`),
    /// 3) Updates Coordinator SQLite and prunes executed groups from the dedup cache.
    pub async fn start_dedup_execute(
        self: &Arc<Self>,
        req: DedupExecuteRequest,
    ) -> AppResult<DedupJobStatus> {
        let lock = self
            .maintenance_lock
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let (_, selected_groups) = self.plan_dedup(&req, false)?;
        let scan = req
            .scan_id
            .ok_or_else(|| AppError::Conflict("请先扫描重复文件".into()))?;
        let total_groups = selected_groups.len();
        let total_trash_assets: usize = selected_groups
            .iter()
            .map(|g| g.trash_asset_ids.len())
            .sum();

        self.dedup_control.send_replace(Control::Run);
        let initial_status = DedupJobStatus {
            scan_id: Some(scan.clone()),
            failure_reasons: BTreeMap::new(),
            paused: false,
            cancelled: false,
            running: true,
            total_groups,
            processed_groups: 0,
            total_trash_assets,
            trashed_count: 0,
            albums_migrated_count: 0,
            migration_failed_count: 0,
            failed_count: 0,
            last_error: None,
            finished_at: None,
        };
        if let Ok(mut guard) = self.dedup_job_status.write() {
            *guard = initial_status.clone();
        }

        let engine = Arc::clone(self);
        self.audit.sources.lock().unwrap().take();
        self.dedup_cache
            .write()
            .map_err(|_| AppError::Internal("cache lock".into()))?
            .take();
        tokio::spawn(async move {
            let _lock = lock;
            let worker = engine.clone();
            let result =
                tokio::spawn(async move { worker.run_dedup(&scan, selected_groups).await }).await;
            if let Ok(mut st) = engine.dedup_job_status.write() {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => st.last_error = Some(e.to_string()),
                    Err(e) => st.last_error = Some(e.to_string()),
                }
                st.running = false;
                st.paused = false;
                st.finished_at = Some(Utc::now().timestamp());
                engine.store.dedup_event(
                    if st.last_error.is_some() {
                        "cleanup_error"
                    } else if st.cancelled {
                        "cleanup_cancel"
                    } else {
                        "cleanup_end"
                    },
                    st.total_groups,
                    st.processed_groups,
                    st.failure_reasons.values().sum(),
                );
                engine.record_info(format!(
                    "去重结束：移入回收站 {}，失败 {}，{}",
                    st.trashed_count,
                    st.failed_count,
                    st.last_error.as_deref().unwrap_or("无错误")
                ));
            }
        });

        Ok(initial_status)
    }

    async fn run_dedup(&self, scan: &str, groups: Vec<DedupGroup>) -> AppResult<()> {
        let mut task = None;
        self.store.dedup_event("cleanup_start", groups.len(), 0, 0);
        let mut control = self.dedup_control.subscribe();
        let mut albums = self.immich.fetch_full_asset_albums_map().await?;
        for g in groups {
            if *control.borrow() == Control::Pause {
                let resumed = tokio::time::timeout(std::time::Duration::from_secs(300), async {
                    control.wait_for(|c| *c != Control::Pause).await.map(|c| *c)
                })
                .await;
                match resumed {
                    Ok(Ok(Control::Cancel)) => break,
                    Ok(Ok(_)) => {}
                    _ => {
                        return Err(AppError::Conflict(
                            "暂停超时，已停止剩余清理，请重新扫描".into(),
                        ));
                    }
                }
                albums = self.immich.fetch_full_asset_albums_map().await?;
            }
            if *control.borrow() == Control::Cancel {
                break;
            }
            let record_id = self.store.begin_dedup(scan, &g, task)?;
            task.get_or_insert(record_id);
            let mut failure_stage = "asset_check";
            let mut migration_error = false;
            let mut migrated = 0;
            let mut trashed = 0;
            let result: AppResult<()> = async {
                // Recheck the keep item, every target and the album snapshot before any write.
                if g.tier == "T1" {
                    failure_stage = "original_audit";
                    self.ensure_originals(&g).await?;
                    failure_stage = "asset_check";
                }
                let mut raw = None;
                let mut reviews = Vec::new();
                for item in &g.items {
                    let id = &item.immich_asset_id;
                    let (asset, review) = self
                        .immich
                        .get_asset_review(id)
                        .await?
                        .ok_or_else(|| AppError::Conflict(format!("资产 {id} 不存在")))?;
                    let current: HashSet<_> = albums
                        .get(id)
                        .into_iter()
                        .flatten()
                        .map(|a| &a.id)
                        .collect();
                    if asset.id != *id
                        || asset.global_status != GlobalStatus::Active
                        || asset.live_photo_video_id.is_some()
                        || current != item.albums.iter().map(|a| &a.id).collect()
                    {
                        return Err(AppError::Conflict(format!(
                            "资产 {id} 或相册已变化，请重新扫描"
                        )));
                    }
                    if g.grade == "A"
                        && (asset.taken_at != item.taken_at
                            || asset.original_filename != item.original_filename)
                    {
                        return Err(AppError::Conflict(
                            "原图名称或拍摄时间有变化，请重新扫描".into(),
                        ));
                    }
                    if g.tier == "T1"
                        && (item
                            .expected
                            .as_ref()
                            .is_none_or(|(raw, _)| !asset.raw_sha1.eq_ignore_ascii_case(raw))
                            || self.store.get_asset(id)?.is_none_or(|r| {
                                r.global_status != GlobalStatus::Active
                                    || !r.raw_sha1.eq_ignore_ascii_case(&asset.raw_sha1)
                                    || r.canonical_taken_at != item.taken_at
                                    || r.live_photo_video_id.is_some()
                            }))
                    {
                        return Err(AppError::Conflict("Immich 文件校验值已变化".into()));
                    }
                    if g.tier == "T0" {
                        if asset.raw_sha1.len() != 40
                            || self
                                .store
                                .get_asset(id)?
                                .is_none_or(|current| current.raw_sha1 != asset.raw_sha1)
                            || raw.as_ref().is_some_and(|r| r != &asset.raw_sha1)
                        {
                            return Err(AppError::Conflict("原始哈希不匹配".into()));
                        }
                        raw = Some(asset.raw_sha1);
                    }
                    reviews.push(review);
                }
                failure_stage = "metadata_conflict";
                let conflicts = ReviewMetadata::conflicts(reviews.iter());
                if !conflicts.is_empty() {
                    return Err(AppError::Conflict(format!(
                        "元数据冲突：{}",
                        conflicts.join("、")
                    )));
                }
                failure_stage = "metadata_missing";
                if !reviews.iter().all(ReviewMetadata::complete) {
                    return Err(AppError::Conflict(
                        "Immich 详情缺少必要元数据，已阻止清理".into(),
                    ));
                }
                failure_stage = "album_migration";
                let mut seen = HashSet::new();
                for album in &g.albums_to_migrate {
                    if !seen.insert(&album.id) {
                        continue;
                    }
                    migration_error = true;
                    self.immich
                        .add_assets_to_album(&album.id, std::slice::from_ref(&g.keep_asset_id))
                        .await?;
                    migration_error = false;
                    migrated += 1;
                }
                for chunk in g.trash_asset_ids.chunks(500) {
                    failure_stage = "trash";
                    let end = trashed + chunk.len();
                    self.store.mark_chunk(record_id, trashed, end, false)?;
                    self.immich.trash_assets(chunk).await?;
                    self.store.mark_chunk(record_id, trashed, end, true)?;
                    failure_stage = "local_index";
                    trashed += chunk.len();
                    let store = self.store.clone();
                    let ids = chunk.to_vec();
                    tokio::task::spawn_blocking(move || {
                        store.set_global_status_batch(&ids, GlobalStatus::Trashed)
                    })
                    .await
                    .map_err(|e| AppError::Internal(e.to_string()))?
                    .map_err(|e| AppError::Internal(format!("回收站已更新，SQLite 需对账: {e}")))?;
                }
                Ok(())
            }
            .await;
            self.store.finish_dedup(
                record_id,
                result.is_err().then_some(failure_stage),
                trashed,
            )?;
            let mut st = self
                .dedup_job_status
                .write()
                .map_err(|_| AppError::Internal("job lock".into()))?;
            st.processed_groups += 1;
            st.trashed_count += trashed;
            st.albums_migrated_count += migrated;
            st.migration_failed_count += usize::from(migration_error);
            if let Err(e) = result {
                *st.failure_reasons.entry(failure_stage.into()).or_default() += 1;
                st.failed_count += g.trash_asset_ids.len() - trashed;
                st.last_error = Some(e.to_string());
                self.record_warn(e.to_string());
                let failures: usize = st.failure_reasons.values().sum();
                if failures >= 3 && failures * 10 >= st.processed_groups {
                    return Err(AppError::Conflict(
                        "失败至少 3 组且达到 10%，已停止剩余批次，请核查操作记录".into(),
                    ));
                }
                if matches!(e, AppError::Internal(_) | AppError::Database(_)) {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn time_fix_bulk_status(&self) -> TimeFixBulkJobStatus {
        self.time_fix_bulk_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Bulk-apply suggested filename timestamps across ALL pages matching the current filter
    /// in a background job (with live progress polling and full `time_fix_history` undo support).
    pub async fn start_time_fix_apply_filtered(
        self: &Arc<Self>,
        req: TimeFixBulkApplyRequest,
    ) -> AppResult<TimeFixBulkJobStatus> {
        let lock = self
            .maintenance_lock
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let scan_query = TimeFixScanQuery {
            category: req.category.clone(),
            min_delta_secs: req.min_delta_secs,
            direction: req.direction.clone(),
            album: req.album.clone(),
            media_type: req.media_type.clone(),
            rule: req.rule.clone(),
            q: req.q.clone(),
            date_from: req.date_from,
            date_to: req.date_to,
            limit: Some(200_000),
            offset: Some(0),
        };
        let scan_res = self.scan_time_fix_candidates_unbounded(scan_query).await?;
        if scan_res.items.len() != scan_res.total_matched {
            return Err(AppError::BadRequest("超过 20 万项，请缩小修复范围".into()));
        }
        if (req.category.as_deref().is_some_and(|v| {
            v.trim().eq_ignore_ascii_case("shift8h") || v.trim().eq_ignore_ascii_case("original")
        }) && req.plan_id.is_none())
            || req
                .plan_id
                .as_ref()
                .is_some_and(|id| *id != scan_res.plan_id)
        {
            return Err(AppError::Conflict(
                "时间修复方案已变化，请刷新后重新确认".into(),
            ));
        }
        let apply_items: Vec<TimeFixApplyItem> = scan_res
            .items
            .into_iter()
            .filter_map(|it| {
                let suggested = it.suggested_taken_at?;
                if suggested == it.current_taken_at || it.reasons.iter().any(|r| r == "export_time")
                {
                    return None;
                }
                Some(TimeFixApplyItem {
                    require_remote_check: it.reasons.iter().any(|r| r == "original"),
                    expected_taken_at: Some(it.current_taken_at),
                    immich_asset_id: it.immich_asset_id,
                    new_taken_at: suggested,
                    new_tz_offset: Some(it.target_tz_offset),
                    rule_note: it.suggested_rule,
                })
            })
            .collect();

        if apply_items.is_empty() {
            return Err(AppError::BadRequest(
                "当前筛选条件下没有可应用建议时间的资产".to_string(),
            ));
        }

        self.invalidate_dedup_after_time_change()?;
        let total_items = apply_items.len();
        let batch_id = super::operation_id("tf");
        let initial = TimeFixBulkJobStatus {
            running: true,
            batch_id: Some(batch_id.clone()),
            total_items,
            processed_items: 0,
            updated_count: 0,
            companion_updated_count: 0,
            failed_count: 0,
            last_error: None,
            finished_at: None,
        };
        if let Ok(mut st) = self.time_fix_bulk_status.write() {
            *st = initial.clone();
        }

        let engine = Arc::clone(self);
        let batch_note = req
            .batch_note
            .unwrap_or_else(|| format!("跨页批量时间修复（{} 项）", total_items));

        tokio::spawn(async move {
            engine.record_info(format!("启动跨页批量时间修复：共 {total_items} 项"));
            let mut updated_total = 0usize;
            let mut companion_total = 0usize;
            let mut failed_total = 0usize;
            let mut processed_total = 0usize;
            let mut last_error: Option<String> = None;
            let _lock = lock;

            // Process in chunks of 100 so progress updates smoothly and memory stays tiny
            for chunk in apply_items.chunks(100) {
                match engine
                    .apply_time_chunk(
                        TimeFixApplyRequest {
                            items: chunk.to_vec(),
                            batch_note: Some(batch_note.clone()),
                        },
                        batch_id.clone(),
                    )
                    .await
                {
                    Ok(res) => {
                        updated_total += res.updated_count;
                        companion_total += res.companion_updated_count;
                        failed_total += res.failed_count;
                        if let Some(err) = res.errors.first() {
                            last_error = Some(err.clone());
                        }
                    }
                    Err(e) => {
                        failed_total += chunk.len();
                        last_error = Some(e.to_string());
                    }
                }
                processed_total += chunk.len();
                if let Ok(mut st) = engine.time_fix_bulk_status.write() {
                    st.processed_items = processed_total;
                    st.updated_count = updated_total;
                    st.companion_updated_count = companion_total;
                    st.failed_count = failed_total;
                    st.last_error = last_error.clone();
                }
            }

            let finished = Utc::now().timestamp();
            if let Ok(mut st) = engine.time_fix_bulk_status.write() {
                st.running = false;
                st.finished_at = Some(finished);
            }
            engine.record_info(format!(
                "跨页批量时间修复完成：成功 {updated_total} 项（含实况视频 {companion_total} 项），失败 {failed_total} 项"
            ));
        });

        Ok(initial)
    }
}

#[cfg(test)]
mod priority_tests {
    use super::*;

    #[test]
    fn explicit_utc_is_not_replaced_by_the_default_zone() {
        assert_eq!(
            assess_time("IMG_20240501_040000.jpg", 1714536000, ExifStatus::Ok, Some(0), 28800, 1750000000),
            (false, 2)
        );
        assert_eq!(
            assess_time("mmexport1732360000123.jpg", 1732360000, ExifStatus::Ok, Some(0), 28800, 1750000000),
            (false, 1)
        );
    }

    #[test]
    fn keep_priority_and_reason_follow_the_same_order() {
        assert!(validate_priority("time,time,albums,exif").is_err());
        assert!(validate_priority("time,exif,resolution,other").is_err());
        let mut a = CandidateMeta {
            id: "a".into(),
            original_filename: "a.jpg".into(),
            media_type: MediaType::Image,
            file_size: 1,
            width: 100,
            height: 100,
            taken_at: 1720000000,
            tz_offset_seconds: 0,
            exif_status: ExifStatus::Ok,
            albums: vec![],
            has_time_anomaly: false,
            time_confidence: 2,
            review: ReviewMetadata::default(),
            live: false,
        };
        let mut b = a.clone();
        b.id = "b".into();
        b.albums.push(DedupAlbumRef {
            id: "1".into(),
            name: "album".into(),
        });
        b.time_confidence = 1;
        let default: Vec<_> = DEFAULT_PRIORITY.split(',').collect();
        let group =
            build_dedup_group(DedupRule::Payload, vec![b.clone(), a.clone()], &default).unwrap();
        assert_eq!(group.items[0].immich_asset_id, "a");
        assert_eq!(group.items[0].reason_code, "time_confidence");
        assert_eq!(group.albums_to_migrate.len(), 1);
        let order = ["albums", "time", "exif", "resolution"];
        let group =
            build_dedup_group(DedupRule::Payload, vec![a.clone(), b.clone()], &order).unwrap();
        assert_eq!(group.items[0].immich_asset_id, "b");
        assert_eq!(group.items[0].reason_code, "album_count");
        b.time_confidence = 2;
        a.review.exif_fields = 3;
        assert_eq!(
            compare_keep(&a, &b, &default),
            (std::cmp::Ordering::Less, "exif_fields")
        );
    }
}
