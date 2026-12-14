//! Snapshot diagnostics use fixed categories. Neither database rows nor asset IDs are exportable.
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};

use super::{DedupScanCache, SyncEngine};
use crate::error::{AppError, AppResult};
use crate::models::{DedupGroup, DedupRule, MediaType};
use crate::store::DedupAssetRow;

type Counts = BTreeMap<&'static str, usize>;
type Index = HashMap<String, DedupAssetRow>;

#[derive(Debug, Default, Clone, Serialize)]
pub(super) struct ScanStats {
    pub ms: BTreeMap<&'static str, u64>,
    pub skipped: Counts,
    pub ignored: usize,
}

impl ScanStats {
    pub fn finish(&mut self, label: &'static str, start: &mut Instant) {
        self.ms.insert(label, start.elapsed().as_millis() as u64);
        *start = Instant::now();
    }
}

pub(super) async fn timed<T>(future: impl Future<Output = T>) -> (T, u64) {
    let start = Instant::now();
    (future.await, start.elapsed().as_millis() as u64)
}

#[derive(Default, Debug, Clone, Serialize)]
struct Breakdown {
    groups: usize,
    members: usize,
    protected: usize,
    same_name: usize,
    different_exif_status: usize,
    different_albums: usize,
    migration_needed: usize,
    time_anomaly: usize,
    max_members: usize,
    copies: Counts,
    byte_spread: Counts,
    fine_spread: Counts,
    time_span: Counts,
    effective_tz: Counts,
    raw_hash: Counts,
    formats: Counts,
    device_mappings: Counts,
    keep_reason: BTreeMap<String, usize>,
    conflict_fields: BTreeMap<String, usize>,
    review_state: Counts,
    confidence: Counts,
    original_time: Counts,
    xmp_2858: usize,
}

fn valid_hash(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn format_kind(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "jpeg",
        "png" => "png",
        "heic" | "heif" => "heif",
        "webp" => "webp",
        "gif" => "gif",
        "dng" | "cr2" | "nef" | "arw" => "raw",
        "mp4" => "mp4",
        "mov" => "mov",
        "mkv" => "mkv",
        _ => "other",
    }
}

fn origin(row: Option<&DedupAssetRow>) -> &'static str {
    match row.map(|r| r.origins) {
        Some(1) => "local_capture",
        Some(2) => "pulled",
        Some(4) => "linked",
        Some(0) | None => "unmapped",
        _ => "mixed_or_other",
    }
}

pub(super) fn time_bin(g: &DedupGroup) -> &'static str {
    if g.items.iter().any(|m| m.taken_at <= 0) {
        return "unknown";
    }
    match g.time_span_seconds {
        0 => "same",
        1..=60 => "within_minute",
        28740..=28860 => "shift_8h",
        s if s % 3600 == 0 => "other_whole_hours",
        _ => "other",
    }
}

fn count(map: &mut Counts, key: &'static str) {
    *map.entry(key).or_default() += 1;
}

fn raw_state(g: &DedupGroup, db: &Index) -> &'static str {
    let mut first: Option<&str> = None;
    let mut same = true;
    for m in &g.items {
        let Some(row) = db.get(&m.immich_asset_id) else {
            return "not_indexed";
        };
        if !valid_hash(&row.raw_sha1) {
            return "invalid_or_missing";
        }
        same &= first
            .get_or_insert(&row.raw_sha1)
            .eq_ignore_ascii_case(&row.raw_sha1);
    }
    if same { "all_equal" } else { "differ" }
}

impl Breakdown {
    fn add(&mut self, g: &DedupGroup, db: &Index) {
        let kept = &g.items[0];
        let n = g.items.len();
        self.groups += 1;
        for e in g.items.iter().filter_map(|m| m.evidence.as_ref()) {
            self.xmp_2858 += usize::from(e.xmp_bytes == 2858);
            count(
                &mut self.original_time,
                match e.confidence.as_str() {
                    "trusted" => "trusted",
                    "assumed" => "assumed",
                    "filename" => "filename",
                    "conflict" => "conflict",
                    _ => "uncertain",
                },
            );
        }
        self.members += n;
        self.max_members = self.max_members.max(n);
        self.protected += usize::from(g.protected);
        for field in &g.conflicts {
            *self.conflict_fields.entry(field.clone()).or_default() += 1;
        }
        count(
            &mut self.review_state,
            if g.protected {
                "live"
            } else if !g.conflicts.is_empty() {
                "conflict"
            } else if !g.metadata_complete {
                "pending"
            } else {
                "consistent"
            },
        );
        count(
            &mut self.confidence,
            match kept.time_confidence {
                2 => "filename_match",
                1 => "plausible",
                _ => "anomaly",
            },
        );
        count(
            &mut self.copies,
            match n {
                2 => "two",
                3 => "three",
                4..=9 => "four_to_nine",
                _ => "ten_plus",
            },
        );
        count(&mut self.time_span, time_bin(g));
        count(&mut self.raw_hash, raw_state(g, db));
        *self
            .keep_reason
            .entry(g.items[1].reason_code.clone())
            .or_default() += 1;
        let mut min = kept.file_size;
        let mut max = min;
        let mut different_albums = false;
        for m in &g.items {
            min = min.min(m.file_size);
            max = max.max(m.file_size);
            count(&mut self.formats, format_kind(&m.original_filename));
            count(
                &mut self.device_mappings,
                origin(db.get(&m.immich_asset_id)),
            );
            different_albums |= m.albums.len() != kept.albums.len()
                || m.albums
                    .iter()
                    .any(|a| !kept.albums.iter().any(|b| b.id == a.id));
        }
        count(
            &mut self.fine_spread,
            if min <= 0 {
                "unknown"
            } else {
                match max - min {
                    0 => "same",
                    435 => "exact_435",
                    1..=511 => "other_1_511",
                    512..=1023 => "512_1023",
                    1024..=2047 => "1024_2047",
                    2048..=2849 => "2048_2849",
                    2850..=3100 => "2850_3100",
                    3101..=4095 => "3101_4095",
                    4096..=16383 => "4096_16383",
                    _ => "16384_plus",
                }
            },
        );
        count(
            &mut self.byte_spread,
            if min <= 0 {
                "unknown"
            } else {
                match max - min {
                    0 => "same",
                    1..=1023 => "under_1k",
                    1024..=1048575 => "under_1m",
                    _ => "one_m_plus",
                }
            },
        );
        count(
            &mut self.effective_tz,
            if g.items
                .iter()
                .all(|m| m.tz_offset_seconds == kept.tz_offset_seconds)
            {
                "same"
            } else {
                "different"
            },
        );
        self.same_name += usize::from(
            !kept.original_filename.is_empty()
                && g.items
                    .iter()
                    .all(|m| m.original_filename == kept.original_filename),
        );
        self.different_exif_status +=
            usize::from(g.items.iter().any(|m| m.exif_status != kept.exif_status));
        self.different_albums += usize::from(different_albums);
        self.migration_needed += usize::from(!g.albums_to_migrate.is_empty());
        self.time_anomaly += usize::from(g.items.iter().any(|m| m.has_time_anomaly));
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct HashStats {
    raw_valid: usize,
    raw_missing: usize,
    raw_malformed: usize,
    payload_valid: usize,
    payload_malformed: usize,
    payload_absent: usize,
    payload_skipped: usize,
    multiple_payload_keys: usize,
    skipped_with_key: usize,
    timezone_recorded: usize,
}

#[derive(Debug, Clone)]
struct Target {
    group: String,
    id: String,
    raw: String,
    payload: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Diagnostics {
    size_outcomes: BTreeMap<&'static str, Counts>,
    clock_direction: Counts,
    manual_reasons: BTreeMap<String, usize>,
    differences: BTreeMap<String, usize>,
    xmp_categories: BTreeMap<String, usize>,
    time_offsets: BTreeMap<String, usize>,
    scan: ScanStats,
    hash: HashStats,
    tiers: BTreeMap<&'static str, Breakdown>,
    samples: Vec<Value>,
    rewrite_candidates: Vec<Value>,
    memory_kib: BTreeMap<&'static str, u64>,
    #[serde(skip)]
    targets: Vec<[Target; 2]>,
}

fn memory() -> BTreeMap<&'static str, u64> {
    let mut out = BTreeMap::new();
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for (source, metric) in [("VmRSS:", "rss"), ("VmHWM:", "peak_rss")] {
            if let Some(n) = status
                .lines()
                .find_map(|line| line.strip_prefix(source))
                .and_then(|s| s.split_whitespace().next()?.parse().ok())
            {
                out.insert(metric, n);
            }
        }
    }
    out
}

fn sample(g: &DedupGroup, db: &Index, reasons: &[&str]) -> Value {
    let keep = &g.items[0];
    let members: Vec<_> = g
        .items
        .iter()
        .take(12)
        .map(|m| {
            let row = db.get(&m.immich_asset_id);
            json!({
                "keep":m.keep, "format":format_kind(&m.original_filename),
                "bytes":m.file_size, "width":m.width, "height":m.height,
                "same_name":m.original_filename == keep.original_filename,
                "delta_s":m.taken_at.saturating_sub(keep.taken_at),
                "tz_offset_s":m.tz_offset_seconds, "db_tz_recorded":row.map(|r|r.tz_recorded),
                "original":m.evidence.as_ref().map(|e|json!({"confidence":e.confidence,"xmp_bytes":e.xmp_bytes,"camera_fields":e.camera_fields,"explicit_offset":e.offset.is_some()})),
                "time_confidence":m.time_confidence,"exif_fields":m.exif_fields,
                "time_anomaly":m.has_time_anomaly, "exif":m.exif_status,
                "album_count":m.albums.len(), "mapping":origin(row),
                "keep_advantage":(!m.keep).then_some(&m.reason_code)
            })
        })
        .collect();
    json!({"grade":g.grade,"manual_reason":g.manual_reason,"audit":g.audit,"differences":g.differences,"conflicts":g.conflicts,"metadata_complete":g.metadata_complete,"tier":g.tier, "rule":g.rule,"media":g.media_type,"protected":g.protected,
           "sample_reasons":reasons,"count":g.items.len(),"raw_hash":raw_state(g, db),
           "time_span":time_bin(g),"migrations":g.albums_to_migrate.len(),"members":members})
}

// Keep the lowest membership hashes per stratum rather than taking the largest files on page 1.
fn nominate<'a>(pool: &mut Vec<&'a DedupGroup>, g: &'a DedupGroup) {
    if pool.len() == 3 && g.group_id >= pool[2].group_id {
        return;
    }
    pool.push(g);
    pool.sort_unstable_by_key(|g| &g.group_id);
    pool.truncate(3);
}

pub(super) fn collect(groups: &[DedupGroup], db: &Index, mut scan: ScanStats) -> Diagnostics {
    let mut start = Instant::now();
    let mut hash = HashStats::default();
    for row in db.values() {
        if row.raw_sha1.is_empty() {
            hash.raw_missing += 1;
        } else if valid_hash(&row.raw_sha1) {
            hash.raw_valid += 1;
        } else {
            hash.raw_malformed += 1;
        }
        match row.payload_sha1.as_deref() {
            Some(s) if valid_hash(s) => hash.payload_valid += 1,
            Some(_) => hash.payload_malformed += 1,
            None => hash.payload_absent += 1,
        }
        hash.payload_skipped += usize::from(row.payload_skipped);
        hash.multiple_payload_keys += usize::from(row.payload_keys > 1);
        hash.skipped_with_key += usize::from(row.payload_skipped && row.payload_keys > 0);
        hash.timezone_recorded += usize::from(row.tz_recorded);
    }
    let mut tiers: BTreeMap<_, _> = ["T0", "T1", "T2", "T3"]
        .into_iter()
        .map(|t| (t, Breakdown::default()))
        .collect();
    let mut pools = BTreeMap::<_, Vec<_>>::new();
    let mut pairs = Vec::new();
    let mut patterns = BTreeMap::new();
    let mut differences = BTreeMap::new();
    let mut xmp_categories = BTreeMap::new();
    let mut time_offsets = BTreeMap::new();
    let mut size_outcomes = BTreeMap::<_, Counts>::new();
    let mut clock_direction = Counts::default();
    let mut manual_reasons = BTreeMap::new();
    for g in groups {
        if g.tier == "T1" {
            if let Some(reason) = &g.manual_reason {
                *manual_reasons.entry(reason.clone()).or_default() += 1;
            }
            count(
                size_outcomes.entry(super::audit::size_bin(g)).or_default(),
                super::audit::outcome(&g.audit),
            );
            for m in &g.items {
                if let Some(e) = &m.evidence {
                    let direction = match e.original_time {
                        Some(_) if e.offset.is_none() => "assumed_zone",
                        Some(t) if m.taken_at > 0 => match m.taken_at.saturating_sub(t) {
                            -28860..=-28740 => "library_minus_8h",
                            28740..=28860 => "library_plus_8h",
                            -60..=60 => "aligned",
                            _ => "other",
                        },
                        _ => "unknown",
                    };
                    count(&mut clock_direction, direction);
                }
            }
        }
        for name in &g.differences {
            *differences.entry(name.clone()).or_default() += 1;
        }
        for e in g.items.iter().filter_map(|m| m.evidence.as_ref()) {
            for name in &e.xmp_categories {
                *xmp_categories.entry(name.clone()).or_default() += 1;
            }
        }
        *time_offsets.entry(time_bin(g).to_string()).or_default() += 1;
        let (tier, rule) = match g.rule {
            DedupRule::Original => ("T0", "original"),
            DedupRule::Payload => ("T1", "payload"),
            DedupRule::ImmichName => ("T2", "immich_name"),
            DedupRule::LibraryName => ("T2", "library_name"),
            DedupRule::Similar => ("T3", "similar"),
        };
        tiers.get_mut(tier).unwrap().add(g, db);
        nominate(pools.entry(rule).or_default(), g);
        let kept = &g.items[0];
        for (flag, label) in [
            (g.items.len() >= 10, "large_group"),
            (g.protected, "live_protected"),
            (!g.conflicts.is_empty(), "metadata_conflict"),
            (super::audit::failed(g), "audit_blocked"),
            (g.grade == "A", "audit_ready"),
            (time_bin(g) == "shift_8h", "shift_8h"),
            (
                g.items.iter().any(|m| m.exif_status != kept.exif_status),
                "exif_conflict",
            ),
            (!g.albums_to_migrate.is_empty(), "migration"),
            (g.items.iter().any(|m| m.has_time_anomaly), "time_anomaly"),
            (
                tier == "T1" && raw_state(g, db) != "differ",
                "payload_index_review",
            ),
        ] {
            if flag {
                nominate(pools.entry(label).or_default(), g);
            }
        }
        // Repeated exact deltas are a lead for inspection, never a deletion signal.
        if tier == "T1" && g.items.len() == 2 && !g.protected {
            let other = &g.items[1];
            let delta = kept.file_size.abs_diff(other.file_size);
            if kept.original_filename == other.original_filename
                && !kept.original_filename.is_empty()
                && kept.file_size.min(other.file_size) > 0
                && delta > 0
                && raw_state(g, db) == "differ"
                && g.items.iter().all(|m| {
                    db.get(&m.immich_asset_id).is_some_and(|r| {
                        r.payload_keys == 1 && r.payload_sha1.as_deref().is_some_and(valid_hash)
                    })
                })
            {
                let row = patterns
                    .entry((format_kind(&kept.original_filename), delta))
                    .or_insert((0usize, 0usize, 0usize));
                row.0 += 1;
                row.1 += usize::from(time_bin(g) == "shift_8h");
                row.2 += usize::from(other.file_size > kept.file_size);
            }
        }
        if tier == "T1"
            && g.items.len() < 10
            && !g.protected
            && g.media_type == MediaType::Image
            && g.items.iter().take(2).all(|m| {
                db.get(&m.immich_asset_id)
                    .and_then(|r| r.payload_sha1.as_deref())
                    .is_some_and(valid_hash)
                    && (1..=MAX_BYTES as i64).contains(&m.file_size)
            })
        {
            pairs.push(g);
        }
    }
    let mut repeated: Vec<_> = patterns.into_iter().filter(|(_, v)| v.0 >= 3).collect();
    repeated.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
    let rewrite_candidates=repeated.into_iter().take(12).map(|((format,delta),(groups,shift,larger))|
        json!({"format":format,"delta_bytes":delta,"groups":groups,"shift_8h":shift,"candidate_larger":larger})
    ).collect();
    pairs.sort_unstable_by_key(|g| &g.group_id);
    let mut strata = BTreeMap::<_, Vec<_>>::new();
    for g in pairs {
        let diff = g.items[0].file_size.abs_diff(g.items[1].file_size);
        let size_bin = match diff {
            0 => 0,
            382 => 1,
            2850..=3108 => 2,
            _ => 3,
        };
        strata
            .entry((
                format_kind(&g.items[0].original_filename),
                time_bin(g),
                size_bin,
            ))
            .or_default()
            .push(g);
    }
    let mut pairs = Vec::new();
    for i in 0..100 {
        for pool in strata.values() {
            if let Some(g) = pool.get(i) {
                pairs.push(*g);
            }
        }
        if pairs.len() >= 100 {
            break;
        }
    }
    pairs.truncate(100);
    pools.insert("verification", pairs.iter().take(3).copied().collect());
    let mut chosen = BTreeMap::<_, (_, Vec<_>)>::new();
    for (reason, pool) in pools {
        for g in pool {
            chosen
                .entry(&g.group_id)
                .or_insert((g, vec![]))
                .1
                .push(reason);
        }
    }
    let samples = chosen
        .values()
        .map(|(g, why)| {
            let mut value = sample(g, db, why);
            if let Some(index) = pairs
                .iter()
                .take(3)
                .position(|pair| pair.group_id == g.group_id)
            {
                value["verification_pair"] = json!(index + 1);
            }
            value
        })
        .collect();
    let targets = pairs
        .iter()
        .map(|g| {
            std::array::from_fn(|i| {
                let row = &db[&g.items[i].immich_asset_id];
                Target {
                    group: g.group_id.clone(),
                    id: row.immich_asset_id.clone(),
                    raw: row.raw_sha1.clone(),
                    payload: row.payload_sha1.clone().unwrap(),
                }
            })
        })
        .collect();
    scan.finish("diagnostics", &mut start);
    Diagnostics {
        size_outcomes,
        clock_direction,
        manual_reasons,
        differences,
        xmp_categories,
        time_offsets,
        scan,
        hash,
        tiers,
        samples,
        targets,
        rewrite_candidates,
        memory_kib: memory(),
    }
}

const MAX_BYTES: usize = 16 * 1024 * 1024;

impl SyncEngine {
    fn diagnostic_cache(&self, scan: &str) -> AppResult<std::sync::Arc<DedupScanCache>> {
        self.dedup_cache
            .read()
            .ok()
            .and_then(|g| g.clone())
            .filter(|cache| cache.id == scan && Utc::now().timestamp() - cache.scanned_at <= 900)
            .ok_or_else(|| AppError::Conflict("扫描结果已更新或过期，请重新扫描".into()))
    }

    pub(crate) fn dedup_report(&self, scan: &str) -> AppResult<Value> {
        let cache = self.diagnostic_cache(scan)?;
        // Keep the old scan API field for compatibility but use a neutral name in reports.
        let mut summary = json!(cache.summary);
        let legacy = summary
            .as_object_mut()
            .unwrap()
            .remove("immich_skipped_false_positive_groups");
        summary["immich_no_new_candidates"] = legacy.unwrap_or_default();
        let job = self.dedup_job_status();
        Ok(json!({
            "schema":"mesh-dedup-v7",
            "audit_run":self.audit_status(),
            "timeline":self.store.dedup_timeline()?,
            "environment":{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"version":env!("CARGO_PKG_VERSION")},
            "last_job":job.scan_id.as_ref().map(|_| json!({
                "running":job.running, "cancelled":job.cancelled, "processed":job.processed_groups,
                "total":job.total_groups,"trashed":job.trashed_count,"failed":job.failed_count,
                "migrations":job.albums_migrated_count,"failure_groups":job.failure_reasons,
                "finished_at":job.finished_at, "has_error":job.last_error.is_some()
            })),
            "version":env!("CARGO_PKG_VERSION"),
            "summary":summary,
            "analysis":cache.diagnostics,
            "verification_pairs":cache.diagnostics.targets.len().min(3),
            "batch_limit":cache.diagnostics.targets.len(),
        }))
    }

    async fn verify_one(&self, target: &Target) -> Value {
        let read = async {
            let permit = self.media_slot().await?;
            let resp = self.immich.download_original(&target.id).await?;
            let bytes = crate::immich::bounded_body(resp, MAX_BYTES).await?;
            let size = bytes.len();
            let (raw, payload, segments, structure) = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let mut segments = Counts::new();
                let payload = crate::exifnorm::inspect_payload(&bytes, |label, len| {
                    *segments.entry(label).or_default() += len
                });
                (
                    hex::encode(Sha1::digest(&bytes)),
                    payload,
                    segments,
                    super::audit::structure(&bytes).err(),
                )
            })
            .await
            .map_err(|_| AppError::Internal("校验任务中断".into()))?;
            Ok::<_, AppError>(json!({
                "bytes":size, "segments":segments,"structure":structure,
                "raw": if !valid_hash(&target.raw) {"not_indexed"} else if raw.eq_ignore_ascii_case(&target.raw) {"match"} else {"mismatch"},
                "payload": match payload {
                    None => "unsupported",
                    Some(p) if p.eq_ignore_ascii_case(&target.payload) => "match",
                    Some(_) => "mismatch"
                }
            }))
        };
        let reason = match tokio::time::timeout(Duration::from_secs(12), read).await {
            Ok(Ok(v)) => return v,
            Ok(Err(AppError::NotFound(_))) => "missing",
            Ok(Err(AppError::BadRequest(_))) => "over_limit",
            Ok(Err(_)) => "read_error",
            Err(_) => "timeout",
        };
        json!({"error":reason})
    }

    pub(crate) async fn verify_dedup_sample(&self, scan: &str) -> AppResult<Value> {
        let _guard = self
            .diagnostic_lock
            .try_lock()
            .map_err(|_| AppError::Conflict("已有抽样校验运行中".into()))?;
        // Copy only the six internal targets. Never accept caller-supplied asset IDs.
        let pairs = self
            .diagnostic_cache(scan)?
            .diagnostics
            .targets
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>();
        let mut results = vec![];
        for (index, [keep, other]) in pairs.into_iter().enumerate() {
            self.diagnostic_cache(scan)?;
            let first = self.verify_one(&keep).await;
            let second = self.verify_one(&other).await;
            results.push(compare_pair(index, first, second));
        }
        self.diagnostic_cache(scan)?;
        Ok(json!({"pairs":results,"max_bytes_per_file":MAX_BYTES}))
    }
}

fn compare_pair(index: usize, keep: Value, candidate: Value) -> Value {
    let mut delta = BTreeMap::new();
    let mut size_delta = None;
    let mut explained = false;
    if let (Some(a), Some(b)) = (keep["bytes"].as_i64(), candidate["bytes"].as_i64()) {
        size_delta = Some(b - a);
        for (member, sign) in [(&keep, -1), (&candidate, 1)] {
            if let Some(segments) = member["segments"].as_object() {
                for (kind, n) in segments {
                    *delta.entry(kind.clone()).or_insert(0i64) +=
                        sign * n.as_i64().unwrap_or_default();
                }
            }
        }
        delta.retain(|_, n| *n != 0);
        explained = b != a
            && delta.values().sum::<i64>() == b - a
            && [&keep, &candidate]
                .iter()
                .all(|x| x["raw"] == "match" && x["payload"] == "match");
    }
    json!({"verification_pair":index+1,"keep":keep,"candidate":candidate,"delta_bytes":size_delta,
        "segment_delta":delta,"metadata_accounts_for_delta":explained})
}

// A single bounded checkpoint. Only a fingerprint of the ordered target set is persisted.
// A fresh server must reconstruct and match the targets before reading any more originals.
const CHECKPOINT: &str = "dedup_verify_v1";
#[derive(serde::Deserialize, Serialize)]
struct Checkpoint {
    #[serde(default)]
    started_at: i64,
    key: String,
    total: usize,
    pairs: Vec<Value>,
}

fn fingerprint(pairs: &[[Target; 2]]) -> String {
    let mut hash = Sha1::new();
    for t in pairs.iter().flatten() {
        for s in [&t.group, &t.id, &t.raw, &t.payload] {
            hash.update((s.len() as u64).to_le_bytes());
            hash.update(s.as_bytes());
        }
    }
    hex::encode(hash.finalize())
}

impl SyncEngine {
    fn read_checkpoint(&self) -> AppResult<Option<Checkpoint>> {
        self.store
            .get_meta(CHECKPOINT)?
            .map(|s| {
                serde_json::from_str(&s).map_err(|_| AppError::Internal("抽检断点损坏".into()))
            })
            .transpose()
    }
    fn save_checkpoint(&self, job: &Checkpoint) -> AppResult<()> {
        self.store.set_meta(
            CHECKPOINT,
            &serde_json::to_string(job).map_err(|e| AppError::Internal(e.to_string()))?,
        )
    }
    pub(crate) fn verification_status(&self, scan: &str) -> AppResult<Value> {
        let running = self.diagnostic_lock.try_lock().is_err();
        let Some(job) = self.read_checkpoint()? else {
            return Ok(json!({"state":"idle"}));
        };
        let cache = self.dedup_cache.read().ok().and_then(|c| c.clone());
        let matches = cache.is_some_and(|c| {
            c.id == scan
                && c.diagnostics
                    .targets
                    .get(..job.total)
                    .is_some_and(|p| fingerprint(p) == job.key)
        });
        if !matches {
            return Ok(json!({"state":"different","running":running}));
        }
        let state = if job.pairs.len() == job.total {
            "complete"
        } else if running {
            "running"
        } else {
            "paused"
        };
        Ok(json!({"state":state,"started_at":job.started_at,"total":job.total,"pairs":job.pairs}))
    }

    pub(crate) fn control_verification(
        self: &Arc<Self>,
        scan: &str,
        action: &str,
        count: usize,
    ) -> AppResult<Value> {
        if action == "pause" {
            if self.verification_status(scan)?["state"] != "running" {
                return Err(AppError::Conflict("这次扫描没有正在运行的抽检".into()));
            }
            self.diagnostic_pause.store(true, Ordering::Release);
            return self.verification_status(scan);
        }
        let guard = self
            .diagnostic_lock
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Conflict("抽检运行中".into()))?;
        let cache = self.diagnostic_cache(scan)?;
        let mut job = match action {
            "start" if (1..=cache.diagnostics.targets.len()).contains(&count) => Checkpoint {
                started_at: Utc::now().timestamp(),
                key: fingerprint(&cache.diagnostics.targets[..count]),
                total: count,
                pairs: vec![],
            },
            "resume" => self
                .read_checkpoint()?
                .ok_or_else(|| AppError::Conflict("没有抽检断点".into()))?,
            _ => return Err(AppError::BadRequest("抽检数量或操作无效".into())),
        };
        let targets = cache
            .diagnostics
            .targets
            .get(..job.total)
            .filter(|p| fingerprint(p) == job.key && job.pairs.len() < job.total)
            .ok_or_else(|| AppError::Conflict("任务已完成或抽检目标已改变，请重新开始".into()))?
            .to_vec();
        self.save_checkpoint(&job)?;
        self.diagnostic_pause.store(false, Ordering::Release);
        let engine = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            for (i, [keep, other]) in targets.iter().enumerate().skip(job.pairs.len()) {
                if engine.diagnostic_pause.load(Ordering::Acquire) {
                    break;
                }
                let a = engine.verify_one(keep).await;
                let b = engine.verify_one(other).await;
                job.pairs.push(compare_pair(i, a, b));
                if engine.save_checkpoint(&job).is_err() {
                    tracing::error!("dedup verification checkpoint write failed");
                    break;
                }
                if (i + 1) % 5 == 0 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        });
        self.verification_status(scan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inspect(bytes: &[u8]) -> (String, Counts) {
        let mut segments = Counts::new();
        let digest = crate::exifnorm::inspect_payload(bytes, |kind, n| {
            *segments.entry(kind).or_default() += n
        })
        .unwrap();
        (digest, segments)
    }
    #[test]
    fn excluded_jpeg_segments_account_for_exact_wire_delta() {
        let plain = b"\xff\xd8\xff\xda\x00\x02a\xff\xd9";
        let tagged = b"\xff\xd8\xff\xe1\x00\x08Exif\0\0\xff\xfe\x00\x03z\xff\xda\x00\x02a\xff\xd9";
        let (hash, parts) = inspect(tagged);
        assert_eq!(hash, inspect(plain).0);
        assert_eq!(parts["jpeg_exif"], 10);
        assert_eq!(parts["jpeg_comment"], 5);
        let a = json!({"bytes":plain.len(),"raw":"match","payload":"match","segments":{}});
        let mut b = json!({"bytes":tagged.len(),"raw":"match","payload":"match","segments":parts});
        assert_eq!(
            compare_pair(0, a.clone(), b.clone())["metadata_accounts_for_delta"],
            true
        );
        b["payload"] = json!("mismatch");
        assert_eq!(compare_pair(0, a, b)["metadata_accounts_for_delta"], false);
    }
    #[test]
    fn png_text_is_counted_but_not_exported() {
        let mut p = b"\x89PNG\r\n\x1a\n\0\0\0\0IHDR\0\0\0\0".to_vec();
        let end = b"\0\0\0\0IEND\0\0\0\0";
        let plain = [p.as_slice(), end].concat();
        p.extend_from_slice(b"\0\0\0\x06tEXtsecret\0\0\0\0");
        p.extend_from_slice(end);
        let (hash, parts) = inspect(&p);
        assert_eq!(hash, inspect(&plain).0);
        assert_eq!(parts, Counts::from([("png_text", 18)]));
        assert!(crate::exifnorm::compute_image_payload_sha1(&p[..30]).is_none());
    }
}
