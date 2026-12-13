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

#[derive(Debug, Clone)]
pub(crate) struct DedupScanCache {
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
    group_id: String,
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
            }
        })
        .collect();

    Some(DedupGroup {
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

fn filter_dedup_groups(
    groups: &[DedupGroup],
    tier: Option<&str>,
    media_type: Option<&str>,
    q: Option<&str>,
) -> Vec<DedupGroup> {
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
        .cloned()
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
        let refresh = query.refresh.unwrap_or(false);
        let default_tz = self.config.default_tz_offset_seconds;

        let cache = if !refresh {
            self.dedup_cache.read().ok().and_then(|g| g.clone())
        } else {
            None
        };

        let cache = match cache {
            Some(c) => c,
            None => {
                let fresh = self.compute_dedup_scan_cache().await?;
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
        let limit = query.limit.unwrap_or(30).clamp(1, 200);
        let offset = query.offset.unwrap_or(0);
        let items = filtered.into_iter().skip(offset).take(limit).collect();

        Ok(DedupScanResponse {
            summary,
            total_matched,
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
        let album_map = album_map.unwrap_or_default();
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
                }
            };

        let mut claimed: HashSet<String> = HashSet::new();
        let mut groups: Vec<DedupGroup> = Vec::new();
        let mut group_seq = 1usize;

        // ------------------------------------------------------------------
        // Tier 1 (T1): Exact pixel payload SHA-1 match (0% false positive)
        // ------------------------------------------------------------------
        let mut by_payload: HashMap<(MediaType, String), Vec<&DedupAssetRow>> = HashMap::new();
        for row in db_by_id.values() {
            if let Some(ref psha) = row.payload_sha1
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
            if let Some(g) = build_dedup_group(
                format!("t1-{group_seq}"),
                "T1",
                "纯像素 SHA-1 完全一致（零误判）",
                members,
            ) {
                for it in &g.items {
                    claimed.insert(it.immich_asset_id.clone());
                }
                groups.push(g);
                group_seq += 1;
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
                    if let Some(g) = build_dedup_group(
                        format!("t2-{group_seq}"),
                        "T2",
                        "Immich 重复组 + 完全同名真副本",
                        bucket,
                    ) {
                        for it in &g.items {
                            claimed.insert(it.immich_asset_id.clone());
                        }
                        groups.push(g);
                        group_seq += 1;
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
                    && let Some(g) = build_dedup_group(
                        format!("t3-{group_seq}"),
                        "T3",
                        "AI 重复组 + 拍摄时间精确到秒 + 分辨率一致",
                        bucket,
                    )
                {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone());
                    }
                    groups.push(g);
                    group_seq += 1;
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
                        if let Some(g) = build_dedup_group(
                            format!("t2-{group_seq}"),
                            "T2",
                            "全库同名 + 同体积真副本（含视频）",
                            members,
                        ) {
                            for it in &g.items {
                                claimed.insert(it.immich_asset_id.clone());
                            }
                            groups.push(g);
                            group_seq += 1;
                        }
                    }
                    cluster.clear();
                }
                cluster.push(row);
            }
            if cluster.len() >= 2 {
                let members: Vec<CandidateMeta> =
                    cluster.iter().map(|r| make_meta_from_db(r)).collect();
                if let Some(g) = build_dedup_group(
                    format!("t2-{group_seq}"),
                    "T2",
                    "全库同名 + 同体积真副本（含视频）",
                    members,
                ) {
                    for it in &g.items {
                        claimed.insert(it.immich_asset_id.clone());
                    }
                    groups.push(g);
                    group_seq += 1;
                }
            }
        }

        // Sort largest reclaimable space first so huge duplicate videos show up right at the top!
        groups.sort_by(|a, b| {
            b.reclaimable_bytes
                .cmp(&a.reclaimable_bytes)
                .then_with(|| b.trash_asset_ids.len().cmp(&a.trash_asset_ids.len()))
                .then_with(|| a.group_id.cmp(&b.group_id))
        });

        self.record_info(format!(
            "安全去重巡检完成：Immich 原始 {} 组（安全拦截疑似误判 {} 组），确认安全真重复 {} 组",
            immich_raw_groups,
            skipped_ai_groups,
            groups.len()
        ));

        Ok(DedupScanCache {
            scanned_at: now,
            immich_raw_groups,
            immich_skipped_false_positive_groups: skipped_ai_groups,
            groups,
        })
    }

    pub fn dedup_job_status(&self) -> DedupJobStatus {
        self.dedup_job_status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Start a background job that:
    /// 1) Migrates all albums from trashed duplicates onto the kept original (if `migrate_albums`),
    /// 2) Soft-deletes duplicate IDs in 500-ID chunks (`DELETE /api/assets`, `force: false`),
    /// 3) Updates Coordinator SQLite and prunes executed groups from the dedup cache.
    pub async fn start_dedup_execute(
        self: &Arc<Self>,
        req: DedupExecuteRequest,
    ) -> AppResult<DedupJobStatus> {
        {
            let guard = self
                .dedup_job_status
                .read()
                .map_err(|_| AppError::Internal("dedup status lock poisoned".to_string()))?;
            if guard.running {
                return Err(AppError::BadRequest(
                    "已有去重清理任务正在后台运行，请等待完成".to_string(),
                ));
            }
        }

        let cache = self
            .dedup_cache
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| {
                AppError::BadRequest("请先执行一次「扫描重复项」预览，再提交清理".to_string())
            })?;

        let selected_groups: Vec<DedupGroup> = if req.apply_all_filtered {
            filter_dedup_groups(
                &cache.groups,
                req.tier.as_deref(),
                req.media_type.as_deref(),
                req.q.as_deref(),
            )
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

        let total_groups = selected_groups.len();
        let total_trash_assets: usize = selected_groups
            .iter()
            .map(|g| g.trash_asset_ids.len())
            .sum();

        let initial_status = DedupJobStatus {
            running: true,
            total_groups,
            processed_groups: 0,
            total_trash_assets,
            trashed_count: 0,
            albums_migrated_count: 0,
            failed_count: 0,
            last_error: None,
            finished_at: None,
        };
        if let Ok(mut guard) = self.dedup_job_status.write() {
            *guard = initial_status.clone();
        }

        let engine = Arc::clone(self);
        let migrate_albums = req.migrate_albums;

        tokio::spawn(async move {
            engine.record_info(format!(
                "安全去重任务启动：{} 组，预计移入回收站 {} 项（自动迁移相册={}）",
                total_groups, total_trash_assets, migrate_albums
            ));

            let mut migrated_albums = 0usize;
            let mut failed_count = 0usize;
            let mut last_error: Option<String> = None;

            // Phase 1: Batch album migration grouped by album_id (500 IDs per PUT)
            if migrate_albums {
                let mut by_album: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for g in &selected_groups {
                    for alb in &g.albums_to_migrate {
                        let list = by_album.entry(alb.id.clone()).or_default();
                        if !list.contains(&g.keep_asset_id) {
                            list.push(g.keep_asset_id.clone());
                        }
                    }
                }
                for (album_id, keep_ids) in by_album {
                    match engine.immich.add_assets_to_album(&album_id, &keep_ids).await {
                        Ok(()) => {
                            migrated_albums += keep_ids.len();
                            if let Ok(mut st) = engine.dedup_job_status.write() {
                                st.albums_migrated_count = migrated_albums;
                            }
                        }
                        Err(e) => {
                            let msg = format!("迁移相册 {album_id} 失败: {e}");
                            engine.record_warn(&msg);
                            failed_count += keep_ids.len();
                            last_error = Some(msg);
                        }
                    }
                }
            }

            // Phase 2: Chunked soft-delete (500 IDs per DELETE /api/assets, force: false)
            let mut trashed_ids_ok: Vec<String> = Vec::with_capacity(total_trash_assets);
            let mut done_group_ids: HashSet<String> = HashSet::with_capacity(total_groups);
            let mut batch_ids: Vec<String> = Vec::with_capacity(500);
            let mut batch_groups: Vec<String> = Vec::new();

            let flush_batch = |batch_ids: &mut Vec<String>,
                               batch_groups: &mut Vec<String>|
             -> (Vec<String>, Vec<String>) {
                (
                    std::mem::take(batch_ids),
                    std::mem::take(batch_groups),
                )
            };

            for g in &selected_groups {
                if !batch_ids.is_empty() && batch_ids.len() + g.trash_asset_ids.len() > 500 {
                    let (ids_to_trash, grp_ids) = flush_batch(&mut batch_ids, &mut batch_groups);
                    match engine.immich.trash_assets(&ids_to_trash).await {
                        Ok(()) => {
                            trashed_ids_ok.extend(ids_to_trash);
                            done_group_ids.extend(grp_ids);
                        }
                        Err(e) => {
                            let msg = format!("批量移入回收站失败: {e}");
                            engine.record_warn(&msg);
                            failed_count += ids_to_trash.len();
                            last_error = Some(msg);
                        }
                    }
                    if let Ok(mut st) = engine.dedup_job_status.write() {
                        st.trashed_count = trashed_ids_ok.len();
                        st.processed_groups = done_group_ids.len();
                        st.failed_count = failed_count;
                        st.last_error = last_error.clone();
                    }
                }
                batch_ids.extend(g.trash_asset_ids.iter().cloned());
                batch_groups.push(g.group_id.clone());
            }

            if !batch_ids.is_empty() {
                let (ids_to_trash, grp_ids) = flush_batch(&mut batch_ids, &mut batch_groups);
                match engine.immich.trash_assets(&ids_to_trash).await {
                    Ok(()) => {
                        trashed_ids_ok.extend(ids_to_trash);
                        done_group_ids.extend(grp_ids);
                    }
                    Err(e) => {
                        let msg = format!("批量移入回收站失败: {e}");
                        engine.record_warn(&msg);
                        failed_count += ids_to_trash.len();
                        last_error = Some(msg);
                    }
                }
            }

            // Phase 3: Update local Coordinator SQLite and prune cache
            if !trashed_ids_ok.is_empty() {
                let store = engine.store.clone();
                let ids_for_db = trashed_ids_ok.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.set_global_status_batch(&ids_for_db, GlobalStatus::DeletedPermanent)
                })
                .await;
            }

            if !done_group_ids.is_empty()
                && let Ok(mut guard) = engine.dedup_cache.write()
                && let Some(ref mut c) = *guard
            {
                c.groups.retain(|g| !done_group_ids.contains(&g.group_id));
            }

            let finished = Utc::now().timestamp();
            if let Ok(mut st) = engine.dedup_job_status.write() {
                st.running = false;
                st.processed_groups = done_group_ids.len();
                st.trashed_count = trashed_ids_ok.len();
                st.albums_migrated_count = migrated_albums;
                st.failed_count = failed_count;
                st.last_error = last_error;
                st.finished_at = Some(finished);
            }
            engine.record_info(format!(
                "安全去重任务完成：已移入 Immich 回收站 {} 项（迁移相册 {} 次，失败 {} 项）",
                trashed_ids_ok.len(),
                migrated_albums,
                failed_count
            ));
        });

        Ok(initial_status)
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
        {
            let guard = self
                .time_fix_bulk_status
                .read()
                .map_err(|_| AppError::Internal("time-fix bulk status lock poisoned".to_string()))?;
            if guard.running {
                return Err(AppError::BadRequest(
                    "已有批量时间修复任务正在后台运行，请等待完成".to_string(),
                ));
            }
        }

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
        let initial = TimeFixBulkJobStatus {
            running: true,
            batch_id: None,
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
            let mut first_batch_id: Option<String> = None;

            // Process in chunks of 100 so progress updates smoothly and memory stays tiny
            for chunk in apply_items.chunks(100) {
                match engine
                    .apply_time_fixes(TimeFixApplyRequest {
                        items: chunk.to_vec(),
                        batch_note: Some(batch_note.clone()),
                    })
                    .await
                {
                    Ok(res) => {
                        if first_batch_id.is_none() {
                            first_batch_id = Some(res.batch_id);
                        }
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
                    st.batch_id = first_batch_id.clone();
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
