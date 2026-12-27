use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;

use crate::error::{AppError, AppResult};
use crate::models::{
    DedupAlbumRef, DedupAssetItem, DedupExecuteRequest, DedupGroup, DedupJobStatus, DedupScanQuery,
    DedupScanResponse, DedupScanSummary, ExifStatus, GlobalStatus, MediaType, TimeFixApplyItem,
    TimeFixApplyRequest, TimeFixBulkApplyRequest, TimeFixBulkJobStatus, TimeFixScanQuery,
};
use crate::store::DedupAssetRow;

use super::SyncEngine;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Control {
    Run,
    Pause,
    Cancel,
}

#[derive(Debug, Clone)]
pub(crate) struct DedupScanCache {
    pub id: String,
    pub scanned_at: i64,
    pub immich_raw_groups: usize,
    pub immich_skipped_false_positive_groups: usize,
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
    raw_sha1: String,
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

fn compute_has_time_anomaly(
    filename: &str,
    taken_at: i64,
    exif_status: ExifStatus,
    tz_explicit: Option<i32>,
    default_tz: i32,
    now: i64,
) -> bool {
    if taken_at < 631_152_000 || taken_at > now + 86_400 {
        return true;
    }
    if exif_status == ExifStatus::VideoTzShifted {
        return true;
    }
    let fn_tz = match (exif_status, tz_explicit) {
        (ExifStatus::Ok, Some(explicit)) if explicit != 0 => explicit,
        _ => default_tz,
    };
    if let Some(m) = crate::exifnorm::parse_filename_timestamp_with_rule(filename, fn_tz, now) {
        let delta = m.timestamp - taken_at;
        let is_exact_tz_shift = default_tz != 0
            && (delta.abs() - i64::from(default_tz.abs())).abs() <= 300;
        if delta <= -3600 || is_exact_tz_shift {
            return true;
        }
    }
    false
}

fn build_dedup_group(
    tier: &str,
    match_reason: &str,
    mut members: Vec<CandidateMeta>,
) -> Option<DedupGroup> {
    if members.len() < 2 {
        return None;
    }

    // Smart Keep Priority (Anti-Immich-Default):
    // 1. Belongs to >= 1 album (never lose organized albums!)
    // 2. More albums (e.g. 2 albums > 1 album)
    // 3. Normal timestamp (no 8h shift / no copy-date anomaly)
    // 4. Real camera EXIF (`ExifStatus::Ok`)
    // 5. Higher pixel resolution (width * height)
    // 6. Larger file size (only AFTER album/time/EXIF are equal)
    // 7. Earlier taken_at
    // 8. Deterministic ID tie-breaker
    members.sort_by(|a, b| {
        let ka = (
            !a.albums.is_empty(),
            a.albums.len(),
            !a.has_time_anomaly,
            a.exif_status == ExifStatus::Ok,
            u64::from(a.width) * u64::from(a.height),
            a.file_size,
            Reverse(a.taken_at),
            Reverse(a.id.as_str()),
        );
        let kb = (
            !b.albums.is_empty(),
            b.albums.len(),
            !b.has_time_anomaly,
            b.exif_status == ExifStatus::Ok,
            u64::from(b.width) * u64::from(b.height),
            b.file_size,
            Reverse(b.taken_at),
            Reverse(b.id.as_str()),
        );
        kb.cmp(&ka)
    });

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

    let keep_reason = if !members[0].albums.is_empty() {
        format!("保留：已在 {} 个相册中", members[0].albums.len())
    } else if !members[0].has_time_anomaly && members.iter().skip(1).any(|m| m.has_time_anomaly) {
        "保留：时间正常（副本时间异常）".to_string()
    } else if members[0].exif_status == ExifStatus::Ok
        && members.iter().skip(1).any(|m| m.exif_status != ExifStatus::Ok)
    {
        "保留：含完整相机 EXIF".to_string()
    } else {
        "保留：最优原件".to_string()
    };

    let items: Vec<DedupAssetItem> = members
        .into_iter()
        .enumerate()
        .map(|(idx, m)| {
            let keep = idx == 0;
            let decision_reason = if keep {
                keep_reason.clone()
            } else if m.has_time_anomaly {
                "移入回收站：重复副本（时间异常）".to_string()
            } else if !m.albums.is_empty() {
                format!("移入回收站：将自动迁移 {} 个相册至保留项", m.albums.len())
            } else {
                "移入回收站：冗余副本".to_string()
            };
            DedupAssetItem {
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
                raw_sha1: m.raw_sha1,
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
        protected: false,
        group_id,
        tier: tier.to_string(),
        match_reason: match_reason.to_string(),
        media_type,
        keep_asset_id: keep_id,
        trash_asset_ids,
        reclaimable_bytes,
        albums_to_migrate: albums_to_migrate_map.into_values().collect(),
        items,
    })
}

fn filter_dedup_groups<'a>(
    groups: &'a [DedupGroup],
    tier: Option<&str>,
    media_type: Option<&str>,
    q: Option<&str>,
) -> Vec<&'a DedupGroup> {
    let tier_norm = tier
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != "ALL");
    let media_norm = media_type
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != "ALL");
    let q_norm = q
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    groups
        .iter()
        .filter(|g| {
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
        .collect()
}

fn summarize_dedup_cache(cache: &DedupScanCache, default_tz: i32) -> DedupScanSummary {
    let mut summary = DedupScanSummary {
        scanned_at: cache.scanned_at,
        immich_raw_groups: cache.immich_raw_groups,
        immich_skipped_false_positive_groups: cache.immich_skipped_false_positive_groups,
        total_groups: cache.groups.len(),
        default_tz_offset_seconds: default_tz,
        ..Default::default()
    };
    for g in &cache.groups {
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
        &self,
        query: DedupScanQuery,
    ) -> AppResult<DedupScanResponse> {
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中".into()))?;
        let refresh = query.refresh.unwrap_or(false);
        if refresh {
            self.dedup_cache
                .write()
                .map_err(|_| AppError::Internal("cache lock".into()))?
                .take();
        }
        let default_tz = self.config.default_tz_offset_seconds;

        let cache = if !refresh {
            self.dedup_cache
                .read()
                .ok()
                .and_then(|g| g.clone())
                .filter(|c| Utc::now().timestamp() - c.scanned_at <= 900)
        } else {
            None
        };

        let cache = match cache {
            Some(c) => c,
            None => {
                let fresh = Arc::new(self.compute_dedup_scan_cache().await?);
                if let Ok(mut guard) = self.dedup_cache.write() {
                    *guard = Some(fresh.clone());
                }
                fresh
            }
        };

        let summary = summarize_dedup_cache(&cache, default_tz);
        let filtered = filter_dedup_groups(
            &cache.groups,
            query.tier.as_deref(),
            query.media_type.as_deref(),
            query.q.as_deref(),
        );
        let total_matched = filtered.len();
        let mut eligible_matched = 0usize;
        let mut eligible_trash_assets = 0usize;
        let mut eligible_reclaimable_bytes = 0i64;
        let mut eligible_album_migrations = 0usize;
        for g in &filtered {
            if !g.protected {
                eligible_matched += 1;
                eligible_trash_assets += g.trash_asset_ids.len();
                eligible_reclaimable_bytes += g.reclaimable_bytes;
                eligible_album_migrations += g.albums_to_migrate.len();
            }
        }
        let limit = query.limit.unwrap_or(30).clamp(1, 200);
        let offset = query.offset.unwrap_or(0);
        let items = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();

        Ok(DedupScanResponse {
            scan_id: cache.id.clone(),
            summary,
            total_matched,
            eligible_matched,
            eligible_trash_assets,
            eligible_reclaimable_bytes,
            eligible_album_migrations,
            items,
        })
    }

    async fn compute_dedup_scan_cache(&self) -> AppResult<DedupScanCache> {
        let default_tz = self.config.default_tz_offset_seconds;
        let now = Utc::now().timestamp();

        let store = self.store.clone();
        let db_rows_fut = tokio::task::spawn_blocking(move || store.list_active_assets_for_dedup());
        let (immich_dups, album_map, db_rows_res) = tokio::join!(
            self.immich.fetch_duplicates(),
            self.immich.fetch_full_asset_albums_map(),
            db_rows_fut,
        );

        let immich_dups = immich_dups?;
        let album_map = album_map?;
        let db_rows = db_rows_res
            .map_err(|e| AppError::Internal(format!("dedup sqlite join error: {e}")))??;

        let immich_raw_groups = immich_dups.len();
        let mut db_by_id: HashMap<String, DedupAssetRow> = HashMap::with_capacity(db_rows.len());
        for row in db_rows {
            db_by_id.insert(row.immich_asset_id.clone(), row);
        }

        // Dimensions lookup from Immich duplicate payload
        let mut dims_by_id: HashMap<String, (u32, u32)> = HashMap::new();
        for g in &immich_dups {
            for a in &g.assets {
                if a.width > 0 && a.height > 0 {
                    dims_by_id.insert(a.id.clone(), (a.width, a.height));
                }
            }
        }

        let make_meta_from_db = |row: &DedupAssetRow| -> CandidateMeta {
            let (width, height) = dims_by_id.get(&row.immich_asset_id).copied().unwrap_or((0, 0));
            let albums = album_map
                .get(&row.immich_asset_id)
                .cloned()
                .unwrap_or_default();
            let has_time_anomaly = compute_has_time_anomaly(
                &row.original_filename,
                row.canonical_taken_at,
                row.exif_status,
                row.tz_offset_explicit,
                default_tz,
                now,
            );
            CandidateMeta {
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
                raw_sha1: row.raw_sha1.clone(),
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
                let has_time_anomaly = compute_has_time_anomaly(
                    &a.original_filename,
                    taken_at,
                    exif_status,
                    tz_explicit,
                    default_tz,
                    now,
                );
                CandidateMeta {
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
                    raw_sha1: db_row.map(|r| r.raw_sha1.clone()).unwrap_or_default(),
                }
            };

        let mut claimed: HashSet<String> = HashSet::new();
        let mut groups: Vec<DedupGroup> = Vec::new();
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
            if let Some(g) = build_dedup_group(
                "T0",
                "文件字节完全一致",
                bucket.into_iter().map(&make_meta_from_db).collect(),
            ) {
                claimed.extend(g.items.iter().map(|it| it.immich_asset_id.clone()));
                groups.push(g);
            }
        }

        // ------------------------------------------------------------------
        // Tier 1 (T1): Matching payload SHA-1 requires manual metadata review
        // ------------------------------------------------------------------
        let mut by_payload: HashMap<(MediaType, String), Vec<&DedupAssetRow>> = HashMap::new();
        for row in db_by_id.values() {
            if !claimed.contains(&row.immich_asset_id)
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
            if let Some(g) = build_dedup_group("T1", "画面完全相同（仅 EXIF/文件头不同）", members)
            {
                for it in &g.items {
                    claimed.insert(it.immich_asset_id.clone());
                }
                groups.push(g);
            }
        }

        // ------------------------------------------------------------------
        // Tier 2a & Tier 3 from Immich GET /api/duplicates
        // ------------------------------------------------------------------
        let mut skipped_ai_groups = 0usize;
        for raw_g in &immich_dups {
            let mut produced_in_group = false;

            // T2a: exact same originalFileName + media_type inside an Immich duplicate group
            let mut by_name: HashMap<(MediaType, String), Vec<CandidateMeta>> = HashMap::new();
            let mut remaining_for_t3: Vec<CandidateMeta> = Vec::new();

            for a in &raw_g.assets {
                if claimed.contains(&a.id) {
                    continue;
                }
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
                    if let Some(g) = build_dedup_group("T2", "同名重复候选", bucket)
                    {
                        for it in &g.items {
                            claimed.insert(it.immich_asset_id.clone());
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
                if claimed.contains(&m.id) {
                    continue;
                }
                if m.taken_at >= 631_152_000 && m.width > 0 && m.height > 0 {
                    by_sec_res
                        .entry((m.media_type, m.taken_at, m.width, m.height))
                        .or_default()
                        .push(m);
                }
            }
            for ((_, _, _, _), bucket) in by_sec_res {
                if bucket.len() >= 2
                    && let Some(g) =
                        build_dedup_group("T3", "AI 识别相似（同秒同分辨率）", bucket)
                {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone());
                    }
                    groups.push(g);
                    produced_in_group = true;
                }
            }

            if !produced_in_group {
                skipped_ai_groups += 1;
            }
        }

        // ------------------------------------------------------------------
        // Tier 2b: Global SQLite exact filename + close file_size match
        // Catches duplicate videos (e.g. 423 MiB MP4) and files Immich AI missed!
        // ------------------------------------------------------------------
        let mut global_by_name: HashMap<(MediaType, String), Vec<&DedupAssetRow>> = HashMap::new();
        for row in db_by_id.values() {
            if claimed.contains(&row.immich_asset_id) || row.file_size <= 0 {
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
                        if let Some(g) =
                            build_dedup_group("T2", "同名且大小相近（含视频）", members)
                        {
                            for it in &g.items {
                                claimed.insert(it.immich_asset_id.clone());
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
                if let Some(g) =
                    build_dedup_group("T2", "同名且大小相近（含视频）", members)
                {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone());
                    }
                    groups.push(g);
                }
            }
        }

        let ignored = self.store.ignored_dedup_groups()?;
        groups.retain(|g| !ignored.contains(&g.group_id));

        // Sort largest reclaimable space first so huge duplicate videos show up right at the top!
        groups.sort_by(|a, b| {
            b.reclaimable_bytes
                .cmp(&a.reclaimable_bytes)
                .then_with(|| b.trash_asset_ids.len().cmp(&a.trash_asset_ids.len()))
                .then_with(|| a.group_id.cmp(&b.group_id))
        });

        self.record_info(format!(
            "安全去重巡检完成：Immich 原始 {} 组（安全拦截疑似误判 {} 组），待复核候选 {} 组",
            immich_raw_groups,
            skipped_ai_groups,
            groups.len()
        ));

        for g in &mut groups {
            g.protected = g.items.iter().any(|i| {
                db_by_id
                    .get(&i.immich_asset_id)
                    .is_some_and(|r| r.live_photo_video_id.is_some())
            });
        }
        Ok(DedupScanCache {
            id: super::operation_id("scan"),
            scanned_at: now,
            immich_raw_groups,
            immich_skipped_false_positive_groups: skipped_ai_groups,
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
        if ignored {
            if let Some(existing) = cache.as_ref() {
                let mut next = (**existing).clone();
                next.groups.retain(|g| g.group_id != id);
                *cache = Some(Arc::new(next));
            }
        } else {
            cache.take();
        }
        Ok(())
    }

    fn prune_dedup_cache_groups(&self, scan_id: &str, groups: &[&DedupGroup]) {
        if groups.is_empty() {
            return;
        }
        let Ok(mut guard) = self.dedup_cache.write() else {
            return;
        };
        let Some(existing) = guard.as_ref() else {
            return;
        };
        if existing.id != scan_id {
            return;
        }
        let removed_gids: HashSet<&str> = groups.iter().map(|g| g.group_id.as_str()).collect();
        let touched_assets: HashSet<&str> = groups
            .iter()
            .flat_map(|g| g.items.iter().map(|it| it.immich_asset_id.as_str()))
            .collect();
        let mut next = (**existing).clone();
        next.groups.retain(|g| {
            !removed_gids.contains(g.group_id.as_str())
                && !g
                    .items
                    .iter()
                    .any(|it| touched_assets.contains(it.immich_asset_id.as_str()))
        });
        *guard = Some(Arc::new(next));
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

    /// Restores all assets trashed during a dedup batch (`scan_id`) from Immich Trash and
    /// marks them ACTIVE in Coordinator SQLite again.
    pub async fn restore_dedup_batch(&self, scan_id: &str) -> AppResult<usize> {
        let _lock = self
            .maintenance_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("后台维护任务运行中，请稍后重试".into()))?;
        let sid = scan_id.trim().to_string();
        if sid.is_empty() {
            return Err(AppError::BadRequest("缺少 scan_id".into()));
        }
        let store = self.store.clone();
        let sid_for_read = sid.clone();
        let ids = tokio::task::spawn_blocking(move || {
            store.dedup_batch_trashed_asset_ids(&sid_for_read)
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        if ids.is_empty() {
            return Err(AppError::BadRequest("该批次没有可从回收站恢复的资产".into()));
        }

        self.immich.restore_from_trash(&ids).await?;
        let count = ids.len();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.set_global_status_batch(&ids, GlobalStatus::Active))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .map_err(|e| AppError::Internal(format!("Immich 已恢复，SQLite 需对账: {e}")))?;

        if let Ok(mut cache) = self.dedup_cache.write() {
            cache.take();
        }
        self.record_info(format!("去重批次 {sid} 已从 Immich 回收站一键恢复 {count} 项资产"));
        Ok(count)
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
        let mut selected_groups: Vec<DedupGroup> = if req.apply_all_filtered {
            let tier_norm = req
                .tier
                .as_deref()
                .map(|s| s.trim().to_ascii_uppercase())
                .unwrap_or_default();
            if !matches!(tier_norm.as_str(), "T0" | "T1" | "T2" | "T3") {
                return Err(AppError::BadRequest(
                    "请先选择具体分类再执行一键全部清理".into(),
                ));
            }
            let mut matched: Vec<DedupGroup> = filter_dedup_groups(
                &cache.groups,
                Some(tier_norm.as_str()),
                req.media_type.as_deref(),
                req.q.as_deref(),
            )
            .into_iter()
            .filter(|g| !g.protected)
            .cloned()
            .collect();
            if let Some(limit) = req.max_groups {
                matched.truncate(limit.max(1));
            }
            matched
        } else {
            let id_set: HashSet<&str> = req.group_ids.iter().map(String::as_str).collect();
            cache
                .groups
                .iter()
                .filter(|g| id_set.contains(g.group_id.as_str()))
                .cloned()
                .collect()
        };

        if selected_groups.is_empty() {
            return Err(AppError::BadRequest("没有可执行的重复分组".to_string()));
        }

        if !req.apply_all_filtered && selected_groups.len() != req.group_ids.len() {
            return Err(AppError::Conflict("包含未知或重复分组".into()));
        }
        if selected_groups.iter().any(|g| g.protected) {
            return Err(AppError::Conflict("实况照片需保留，已阻止清理".into()));
        }
        if let Some(id) = req.keep_asset_id {
            if selected_groups.len() != 1
                || !selected_groups[0]
                    .items
                    .iter()
                    .any(|m| m.immich_asset_id == id)
            {
                return Err(AppError::BadRequest("保留项不在当前组".into()));
            }
            let g = &mut selected_groups[0];
            g.keep_asset_id = id.clone();
            g.trash_asset_ids = g
                .items
                .iter()
                .filter(|m| m.immich_asset_id != id)
                .map(|m| m.immich_asset_id.clone())
                .collect();
            let keep = g.items.iter().find(|m| m.immich_asset_id == id).unwrap();
            g.albums_to_migrate = g
                .items
                .iter()
                .flat_map(|m| &m.albums)
                .filter(|a| !keep.albums.iter().any(|k| k.id == a.id))
                .cloned()
                .collect();
        }
        if !req.migrate_albums
            && selected_groups
                .iter()
                .any(|g| !g.albums_to_migrate.is_empty())
        {
            return Err(AppError::Conflict("当前分组需要迁移相册".into()));
        }
        let total_groups = selected_groups.len();
        let total_trash_assets: usize = selected_groups
            .iter()
            .map(|g| g.trash_asset_ids.len())
            .sum();

        self.dedup_control.send_replace(Control::Run);
        let initial_status = DedupJobStatus {
            scan_id: Some(cache.id.clone()),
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
            started_at: Some(Utc::now().timestamp()),
            finished_at: None,
        };
        if let Ok(mut guard) = self.dedup_job_status.write() {
            *guard = initial_status.clone();
        }

        let engine = Arc::clone(self);
        let scan = cache.id.clone();
        if req.apply_all_filtered && req.max_groups.is_none() {
            self.dedup_cache
                .write()
                .map_err(|_| AppError::Internal("cache lock".into()))?
                .take();
        }
        tokio::spawn(async move {
            let _lock = lock;
            let worker = engine.clone();
            let result =
                tokio::spawn(async move { worker.run_dedup(&scan, selected_groups).await }).await;
            let fatal = matches!(
                &result,
                Err(_) | Ok(Err(AppError::Internal(_))) | Ok(Err(AppError::Database(_)))
            );
            if fatal
                && let Ok(mut c) = engine.dedup_cache.write()
            {
                c.take();
            }
            if let Ok(mut st) = engine.dedup_job_status.write() {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => st.last_error = Some(e.to_string()),
                    Err(e) => st.last_error = Some(e.to_string()),
                }
                st.running = false;
                st.paused = false;
                st.finished_at = Some(Utc::now().timestamp());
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

    async fn verify_dedup_group(
        &self,
        g: &DedupGroup,
        albums: &HashMap<String, Vec<DedupAlbumRef>>,
    ) -> AppResult<()> {
        let mut raw = None;
        for item in &g.items {
            let id = &item.immich_asset_id;
            let asset = self
                .immich
                .get_asset_info(id)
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
            } else if item.raw_sha1.len() == 40
                && item.raw_sha1.bytes().all(|b| b.is_ascii_hexdigit())
                && asset.raw_sha1.len() == 40
                && asset.raw_sha1.bytes().all(|b| b.is_ascii_hexdigit())
                && !asset.raw_sha1.eq_ignore_ascii_case(&item.raw_sha1)
            {
                return Err(AppError::Conflict(format!(
                    "资产 {id} 原文件在扫描后已变化，请重新扫描"
                )));
            }
        }
        Ok(())
    }

    async fn begin_dedup_batch_async(&self, scan: &str, groups: &[&DedupGroup]) -> AppResult<Vec<i64>> {
        let store = self.store.clone();
        let scan = scan.to_string();
        let owned: Vec<DedupGroup> = groups.iter().map(|g| (*g).clone()).collect();
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&DedupGroup> = owned.iter().collect();
            store.begin_dedup_batch(&scan, &refs)
        })
        .await
        .map_err(|e| AppError::Internal(format!("dedup sqlite join error: {e}")))?
    }

    async fn finish_dedup_batch_async(&self, outcomes: Vec<(i64, bool, usize)>) -> AppResult<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.finish_dedup_batch(&outcomes))
            .await
            .map_err(|e| AppError::Internal(format!("dedup sqlite join error: {e}")))?
    }

    async fn finish_dedup_async(&self, id: i64, complete: bool, count: usize) -> AppResult<()> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.finish_dedup(id, complete, count))
            .await
            .map_err(|e| AppError::Internal(format!("dedup sqlite join error: {e}")))?
    }

    async fn run_dedup(&self, scan: &str, groups: Vec<DedupGroup>) -> AppResult<()> {
        use futures_util::stream::{self, StreamExt};

        const MACRO_BATCH_GROUPS: usize = 250;
        const VERIFY_CONCURRENCY: usize = 8;
        const MIGRATE_CONCURRENCY: usize = 4;
        const TRASH_CHUNK_LIMIT: usize = 500;

        let mut control = self.dedup_control.subscribe();
        let collect_ids = |slice: &[DedupGroup]| -> Vec<String> {
            slice
                .iter()
                .flat_map(|g| g.items.iter().map(|it| it.immich_asset_id.clone()))
                .collect()
        };
        let mut albums = self
            .immich
            .fetch_albums_for_assets(&collect_ids(&groups))
            .await?;

        let mut batch_start = 0usize;
        while batch_start < groups.len() {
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
                albums = self
                    .immich
                    .fetch_albums_for_assets(&collect_ids(&groups[batch_start..]))
                    .await?;
            }
            if *control.borrow() == Control::Cancel {
                break;
            }

            let batch_end = (batch_start + MACRO_BATCH_GROUPS).min(groups.len());
            let slice = &groups[batch_start..batch_end];
            batch_start = batch_end;

            // Step A: bounded concurrent read-only verification before any write.
            let verify_futs: Vec<_> = slice
                .iter()
                .enumerate()
                .map(|(local_idx, g)| {
                    let albums_ref = &albums;
                    async move { (local_idx, self.verify_dedup_group(g, albums_ref).await) }
                })
                .collect();
            let verify_results: Vec<(usize, AppResult<()>)> = stream::iter(verify_futs)
                .buffer_unordered(VERIFY_CONCURRENCY)
                .collect()
                .await;

            // Re-check Pause/Cancel before starting any mutations for this macro-batch.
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
                albums = self
                    .immich
                    .fetch_albums_for_assets(&collect_ids(&groups[batch_start - slice.len()..]))
                    .await?;
                batch_start -= slice.len();
                continue;
            }
            if *control.borrow() == Control::Cancel {
                break;
            }

            let mut verified_groups: Vec<&DedupGroup> = Vec::new();
            let mut failed_verify: Vec<(&DedupGroup, AppError)> = Vec::new();
            for (local_idx, res) in verify_results {
                match res {
                    Ok(()) => verified_groups.push(&slice[local_idx]),
                    Err(e) => failed_verify.push((&slice[local_idx], e)),
                }
            }

            if !failed_verify.is_empty() {
                let fail_refs: Vec<&DedupGroup> = failed_verify.iter().map(|(g, _)| *g).collect();
                let fail_rids = self.begin_dedup_batch_async(scan, &fail_refs).await?;
                let fail_outcomes: Vec<(i64, bool, usize)> =
                    fail_rids.into_iter().map(|id| (id, false, 0)).collect();
                self.finish_dedup_batch_async(fail_outcomes).await?;
                let mut fatal_err: Option<AppError> = None;
                {
                    let mut st = self
                        .dedup_job_status
                        .write()
                        .map_err(|_| AppError::Internal("job lock".into()))?;
                    for (g, e) in failed_verify {
                        st.processed_groups += 1;
                        st.failed_count += g.trash_asset_ids.len();
                        st.last_error = Some(e.to_string());
                        self.record_warn(e.to_string());
                        if matches!(e, AppError::Internal(_) | AppError::Database(_))
                            && fatal_err.is_none()
                        {
                            fatal_err = Some(e);
                        }
                    }
                }
                if let Some(e) = fatal_err {
                    return Err(e);
                }
            }

            if verified_groups.is_empty() {
                continue;
            }

            // Record every verified group as 'running' in one SQLite transaction before writing to Immich.
            let record_ids = self.begin_dedup_batch_async(scan, &verified_groups).await?;

            // Step B: cross-group album migration batched per album_id (up to 4 albums concurrently).
            // Per-ID response confirmation ensures a single failed asset only blocks its own group.
            let mut album_to_keeps: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut album_seen_keeps: HashMap<String, HashSet<String>> = HashMap::new();
            let mut group_expected_albums: Vec<HashSet<String>> =
                vec![HashSet::new(); verified_groups.len()];
            for (vidx, g) in verified_groups.iter().enumerate() {
                for alb in &g.albums_to_migrate {
                    if group_expected_albums[vidx].insert(alb.id.clone()) {
                        let seen_set = album_seen_keeps.entry(alb.id.clone()).or_default();
                        if seen_set.insert(g.keep_asset_id.clone()) {
                            album_to_keeps
                                .entry(alb.id.clone())
                                .or_default()
                                .push(g.keep_asset_id.clone());
                        }
                    }
                }
            }

            let migrate_futs: Vec<_> = album_to_keeps
                .into_iter()
                .map(|(album_id, keep_ids)| async move {
                    let res = self
                        .immich
                        .add_assets_to_album_per_item(&album_id, &keep_ids)
                        .await;
                    (album_id, res)
                })
                .collect();
            let album_results: Vec<(String, AppResult<HashSet<String>>)> =
                stream::iter(migrate_futs)
                    .buffer_unordered(MIGRATE_CONCURRENCY)
                    .collect()
                    .await;

            let mut album_confirmed: HashMap<String, HashSet<String>> = HashMap::new();
            let mut album_errors: HashMap<String, String> = HashMap::new();
            let mut album_fatal: Option<AppError> = None;
            for (album_id, res) in album_results {
                match res {
                    Ok(set) => {
                        album_confirmed.insert(album_id, set);
                    }
                    Err(e) => {
                        if matches!(e, AppError::Internal(_) | AppError::Database(_))
                            && album_fatal.is_none()
                        {
                            album_fatal = Some(e);
                        } else {
                            album_errors.insert(album_id, e.to_string());
                        }
                    }
                }
            }

            let mut ready_to_trash: Vec<(&DedupGroup, i64, usize)> = Vec::new();
            let mut mig_failed: Vec<(&DedupGroup, i64, usize, AppError)> = Vec::new();
            for (vidx, (&g, rid)) in verified_groups.iter().zip(record_ids).enumerate() {
                let mut migrated = 0usize;
                let mut failed_err: Option<AppError> = None;
                for alb_id in &group_expected_albums[vidx] {
                    if let Some(confirmed) = album_confirmed.get(alb_id)
                        && confirmed.contains(&g.keep_asset_id)
                    {
                        migrated += 1;
                    } else if let Some(msg) = album_errors.get(alb_id) {
                        failed_err = Some(AppError::Immich(msg.clone()));
                        break;
                    } else if album_fatal.is_some() {
                        failed_err = Some(AppError::Internal("相册迁移遇到内部错误".into()));
                        break;
                    } else {
                        failed_err = Some(AppError::Conflict(format!(
                            "相册 {alb_id} 未确认迁移保留项 {}",
                            g.keep_asset_id
                        )));
                        break;
                    }
                }
                match failed_err {
                    None => ready_to_trash.push((g, rid, migrated)),
                    Some(e) => mig_failed.push((g, rid, migrated, e)),
                }
            }

            let mut pruned_groups: Vec<&DedupGroup> = Vec::new();
            if !mig_failed.is_empty() {
                let outcomes: Vec<(i64, bool, usize)> =
                    mig_failed.iter().map(|(_, rid, _, _)| (*rid, false, 0)).collect();
                self.finish_dedup_batch_async(outcomes).await?;
                let mut fatal_err: Option<AppError> = album_fatal.take();
                {
                    let mut st = self
                        .dedup_job_status
                        .write()
                        .map_err(|_| AppError::Internal("job lock".into()))?;
                    for (g, _, migrated, e) in mig_failed {
                        if migrated > 0 {
                            pruned_groups.push(g);
                        }
                        st.processed_groups += 1;
                        st.albums_migrated_count += migrated;
                        st.migration_failed_count += 1;
                        st.failed_count += g.trash_asset_ids.len();
                        st.last_error = Some(e.to_string());
                        self.record_warn(e.to_string());
                        if matches!(e, AppError::Internal(_) | AppError::Database(_))
                            && fatal_err.is_none()
                        {
                            fatal_err = Some(e);
                        }
                    }
                }
                if let Some(e) = fatal_err {
                    self.prune_dedup_cache_groups(scan, &pruned_groups);
                    return Err(e);
                }
            } else if let Some(e) = album_fatal {
                let outcomes: Vec<(i64, bool, usize)> = ready_to_trash
                    .iter()
                    .map(|(_, rid, _)| (*rid, false, 0))
                    .collect();
                let _ = self.finish_dedup_batch_async(outcomes).await;
                self.prune_dedup_cache_groups(scan, &pruned_groups);
                return Err(e);
            }

            // Step C: cross-group batched soft-trash (up to 500 IDs/request, never splitting normal groups).
            let mut trash_batches: Vec<Vec<(&DedupGroup, i64, usize)>> = Vec::new();
            let mut current_batch: Vec<(&DedupGroup, i64, usize)> = Vec::new();
            let mut current_ids = 0usize;
            for entry in ready_to_trash {
                let count = entry.0.trash_asset_ids.len();
                if !current_batch.is_empty() && current_ids + count > TRASH_CHUNK_LIMIT {
                    trash_batches.push(std::mem::take(&mut current_batch));
                    current_ids = 0;
                }
                current_ids += count;
                current_batch.push(entry);
            }
            if !current_batch.is_empty() {
                trash_batches.push(current_batch);
            }

            let mut tbatch_iter = trash_batches.into_iter().peekable();
            while let Some(tbatch) = tbatch_iter.next() {
                if *control.borrow() == Control::Cancel {
                    let remaining: Vec<(i64, bool, usize)> = std::iter::once(tbatch)
                        .chain(tbatch_iter)
                        .flatten()
                        .map(|(_, rid, _)| (rid, false, 0))
                        .collect();
                    let _ = self.finish_dedup_batch_async(remaining).await;
                    self.prune_dedup_cache_groups(scan, &pruned_groups);
                    return Ok(());
                }
                if tbatch.len() == 1 && tbatch[0].0.trash_asset_ids.len() > TRASH_CHUNK_LIMIT {
                    // Single oversized group: chunk per 500 IDs so partial progress is recorded accurately.
                    let (g, rid, migrated) = tbatch[0];
                    let mut trashed = 0usize;
                    let mut trash_err: Option<AppError> = None;
                    for chunk in g.trash_asset_ids.chunks(TRASH_CHUNK_LIMIT) {
                        if *control.borrow() == Control::Cancel {
                            break;
                        }
                        if let Err(e) = self.immich.trash_assets(chunk).await {
                            trash_err = Some(e);
                            break;
                        }
                        trashed += chunk.len();
                        let store = self.store.clone();
                        let ids = chunk.to_vec();
                        if let Err(e) = tokio::task::spawn_blocking(move || {
                            store.set_global_status_batch(&ids, GlobalStatus::Trashed)
                        })
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))
                        .and_then(|r| {
                            r.map_err(|e| {
                                AppError::Internal(format!("回收站已更新，SQLite 需对账: {e}"))
                            })
                        }) {
                            trash_err = Some(e);
                            break;
                        }
                    }
                    self.finish_dedup_async(rid, trash_err.is_none() && trashed == g.trash_asset_ids.len(), trashed).await?;
                    if trash_err.is_none() || migrated > 0 || trashed > 0 {
                        pruned_groups.push(g);
                    }
                    let fatal_err = {
                        let mut st = self
                            .dedup_job_status
                            .write()
                            .map_err(|_| AppError::Internal("job lock".into()))?;
                        st.processed_groups += 1;
                        st.trashed_count += trashed;
                        st.albums_migrated_count += migrated;
                        if let Some(e) = trash_err {
                            st.failed_count += g.trash_asset_ids.len() - trashed;
                            st.last_error = Some(e.to_string());
                            self.record_warn(e.to_string());
                            if matches!(e, AppError::Internal(_) | AppError::Database(_)) {
                                Some(e)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(e) = fatal_err {
                        let remaining: Vec<(i64, bool, usize)> = tbatch_iter
                            .flatten()
                            .map(|(_, rid, _)| (rid, false, 0))
                            .collect();
                        let _ = self.finish_dedup_batch_async(remaining).await;
                        self.prune_dedup_cache_groups(scan, &pruned_groups);
                        return Err(e);
                    }
                    continue;
                }

                let all_ids: Vec<String> = tbatch
                    .iter()
                    .flat_map(|(g, _, _)| g.trash_asset_ids.iter().cloned())
                    .collect();
                match self.immich.trash_assets(&all_ids).await {
                    Ok(()) => {
                        let store = self.store.clone();
                        let ids_for_db = all_ids;
                        let db_res = tokio::task::spawn_blocking(move || {
                            store.set_global_status_batch(&ids_for_db, GlobalStatus::Trashed)
                        })
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))
                        .and_then(|r| {
                            r.map_err(|e| {
                                AppError::Internal(format!("回收站已更新，SQLite 需对账: {e}"))
                            })
                        });
                        if let Err(e) = db_res {
                            let outcomes: Vec<(i64, bool, usize)> = tbatch
                                .iter()
                                .map(|(g, rid, _)| (*rid, false, g.trash_asset_ids.len()))
                                .chain(
                                    tbatch_iter
                                        .flatten()
                                        .map(|(_, rid, _)| (rid, false, 0)),
                                )
                                .collect();
                            let _ = self.finish_dedup_batch_async(outcomes).await;
                            for (g, _, _) in &tbatch {
                                pruned_groups.push(*g);
                            }
                            self.prune_dedup_cache_groups(scan, &pruned_groups);
                            let mut st = self
                                .dedup_job_status
                                .write()
                                .map_err(|_| AppError::Internal("job lock".into()))?;
                            st.processed_groups += tbatch.len();
                            st.trashed_count +=
                                tbatch.iter().map(|(g, _, _)| g.trash_asset_ids.len()).sum::<usize>();
                            st.albums_migrated_count +=
                                tbatch.iter().map(|(_, _, m)| *m).sum::<usize>();
                            st.last_error = Some(e.to_string());
                            self.record_warn(e.to_string());
                            return Err(e);
                        }
                        let outcomes: Vec<(i64, bool, usize)> = tbatch
                            .iter()
                            .map(|(g, rid, _)| (*rid, true, g.trash_asset_ids.len()))
                            .collect();
                        self.finish_dedup_batch_async(outcomes).await?;
                        let mut st = self
                            .dedup_job_status
                            .write()
                            .map_err(|_| AppError::Internal("job lock".into()))?;
                        for (g, _, migrated) in tbatch {
                            pruned_groups.push(g);
                            st.processed_groups += 1;
                            st.trashed_count += g.trash_asset_ids.len();
                            st.albums_migrated_count += migrated;
                        }
                    }
                    Err(e) => {
                        let outcomes: Vec<(i64, bool, usize)> =
                            tbatch.iter().map(|(_, rid, _)| (*rid, false, 0)).collect();
                        self.finish_dedup_batch_async(outcomes).await?;
                        let fatal_err = {
                            let mut st = self
                                .dedup_job_status
                                .write()
                                .map_err(|_| AppError::Internal("job lock".into()))?;
                            let fatal = matches!(e, AppError::Internal(_) | AppError::Database(_));
                            st.last_error = Some(e.to_string());
                            self.record_warn(e.to_string());
                            for (g, _, migrated) in tbatch {
                                // Prune uncertain/timeout groups too so manual cache won't blindly replay DELETE.
                                pruned_groups.push(g);
                                st.processed_groups += 1;
                                st.albums_migrated_count += migrated;
                                st.failed_count += g.trash_asset_ids.len();
                            }
                            if fatal { Some(e) } else { None }
                        };
                        if let Some(e) = fatal_err {
                            let remaining: Vec<(i64, bool, usize)> = tbatch_iter
                                .flatten()
                                .map(|(_, rid, _)| (rid, false, 0))
                                .collect();
                            let _ = self.finish_dedup_batch_async(remaining).await;
                            self.prune_dedup_cache_groups(scan, &pruned_groups);
                            return Err(e);
                        }
                    }
                }
            }

            // Step D: prune cache at most once per macro-batch.
            self.prune_dedup_cache_groups(scan, &pruned_groups);
        }
        Ok(())
    }

    pub fn time_fix_bulk_status(&self) -> TimeFixBulkJobStatus {
        self.time_fix_bulk_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn control_time_fix(
        &self,
        batch_id: &str,
        action: &str,
    ) -> AppResult<TimeFixBulkJobStatus> {
        let mut status = self
            .time_fix_bulk_status
            .write()
            .map_err(|_| AppError::Internal("time_fix_bulk_status lock".into()))?;
        if !status.running || status.cancelled || status.batch_id.as_deref() != Some(batch_id) {
            return Err(AppError::Conflict("批量时间修复任务已改变或结束".into()));
        }
        let command = match action {
            "pause" => Control::Pause,
            "resume" => Control::Run,
            "cancel" => Control::Cancel,
            _ => return Err(AppError::BadRequest("无效的时间修复控制操作".into())),
        };
        status.cancelled = command == Control::Cancel;
        status.paused = command == Control::Pause;
        self.time_fix_control.send_replace(command);
        Ok(status.clone())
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
            limit: None,
            offset: Some(0),
        };
        let scan_res = self.scan_time_fix_candidates_unbounded(scan_query).await?;
        let apply_items: Vec<TimeFixApplyItem> = scan_res
            .items
            .into_iter()
            .filter_map(|it| {
                let suggested = it.suggested_taken_at?;
                if suggested == it.current_taken_at {
                    return None;
                }
                Some(TimeFixApplyItem {
                    immich_asset_id: it.immich_asset_id,
                    new_taken_at: suggested,
                    new_tz_offset: Some(it.target_tz_offset),
                    rule_note: it.suggested_rule,
                })
            })
            .collect();

        if apply_items.is_empty() {
            return Err(AppError::BadRequest(
                "当前筛选条件下没有可应用文件名建议时间的资产".to_string(),
            ));
        }

        let total_items = apply_items.len();
        let batch_id = super::operation_id("tf");
        self.time_fix_control.send_replace(Control::Run);
        let initial = TimeFixBulkJobStatus {
            running: true,
            paused: false,
            cancelled: false,
            batch_id: Some(batch_id.clone()),
            total_items,
            processed_items: 0,
            updated_count: 0,
            companion_updated_count: 0,
            failed_count: 0,
            last_error: None,
            started_at: Some(Utc::now().timestamp()),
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
            let mut control = engine.time_fix_control.subscribe();
            let mut updated_total = 0usize;
            let mut companion_total = 0usize;
            let mut failed_total = 0usize;
            let mut processed_total = 0usize;
            let mut last_error: Option<String> = None;
            let mut was_cancelled = false;
            let _lock = lock;

            // Process in chunks of 100 so progress updates smoothly and memory stays tiny
            for chunk in apply_items.chunks(100) {
                if *control.borrow() == Control::Pause {
                    let resumed =
                        tokio::time::timeout(std::time::Duration::from_secs(300), async {
                            control.wait_for(|c| *c != Control::Pause).await.map(|c| *c)
                        })
                        .await;
                    match resumed {
                        Ok(Ok(Control::Cancel)) => {
                            was_cancelled = true;
                            break;
                        }
                        Ok(Ok(_)) => {}
                        _ => {
                            was_cancelled = true;
                            last_error = Some("暂停超时，已停止剩余批量时间修复".to_string());
                            break;
                        }
                    }
                }
                if *control.borrow() == Control::Cancel {
                    was_cancelled = true;
                    break;
                }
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
                st.paused = false;
                st.cancelled = was_cancelled;
                if last_error.is_some() {
                    st.last_error = last_error.clone();
                }
                st.finished_at = Some(finished);
            }
            engine.record_info(format!(
                "跨页批量时间修复{}：成功 {updated_total} 项（含实况视频 {companion_total} 项），失败 {failed_total} 项",
                if was_cancelled { "已中止" } else { "完成" }
            ));
        });

        Ok(initial)
    }
}
