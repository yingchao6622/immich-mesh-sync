use super::*;
use crate::models::{OriginalAudit, OriginalEvidence};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Runtime {
    pause: AtomicBool,

    downloaded: AtomicUsize,
    retries: AtomicUsize,
    stalled: AtomicBool,
    progress: Mutex<Progress>,
    pub(super) preview: Mutex<Option<(String, String)>>,
    pub(super) phase: AtomicUsize,
    pub(in crate::syncengine) sources: Mutex<Option<super::Sources>>,
}
#[derive(Default)]
struct Progress {
    started: Option<std::time::Instant>,
    elapsed: u64,
    total: usize,
    done: usize,
    blocked: usize,
    running: bool,
    outcomes: BTreeMap<&'static str, usize>,
    mode: &'static str,
    stop_reason: Option<&'static str>,
}

pub(super) fn outcome(code: &str) -> &'static str {
    match code {
        "verified" => "verified",
        "pending" => "pending",
        "live" | "jpeg_mpf" | "animated_png" | "motion_metadata" | "motion_video" => {
            "protected_media"
        }
        "over_limit" => "over_limit",
        "temp_error" | "read_error" | "timeout" | "busy" => "unavailable",
        "format" | "payload_unsupported" => "unsupported",
        _ => "invalid",
    }
}

pub(super) fn size_bin(g: &DedupGroup) -> &'static str {
    match g
        .items
        .iter()
        .map(|m| m.file_size)
        .max()
        .unwrap_or_default()
    {
        ..=0 => "unknown",
        1..=4_194_304 => "up_to_4",
        4_194_305..=16_777_216 => "4_to_16",
        16_777_217..=33_554_432 => "16_to_32",
        33_554_433..=134_217_728 => "32_to_128",
        _ => "over_128",
    }
}

// Pick one group per stratum per round. Group IDs hash sorted membership, so
// neither page order nor largest-first display order selects the first sample.
fn queue(groups: &[DedupGroup], positions: Vec<usize>, action: &str, limit: usize) -> Vec<usize> {
    let mut bins = BTreeMap::new();
    for i in positions {
        let g = &groups[i];
        if g.tier != "T1" || g.protected {
            continue;
        }
        let include = match action {
            "retry_limit" => g.audit == "over_limit" && g.retry_limit,
            "retry" if g.audit == "over_limit" => g.retry_limit,
            "retry" => {
                failed(g) && g.audit != "invalid_index" && outcome(&g.audit) != "protected_media"
            }
            "start" => g.audit == "pending",
            _ => false,
        };
        if !include {
            continue;
        }
        let Some(first) = g.items.first() else {
            continue;
        };
        let key = (
            size_bin(g),
            diagnostics::format_kind(&first.original_filename),
            diagnostics::time_bin(g),
        );
        bins.entry(key).or_insert_with(Vec::new).push(i);
    }
    let mut ranked = Vec::new();
    for bucket in bins.values_mut() {
        bucket.sort_unstable_by_key(|&i| &groups[i].group_id);
        ranked.extend(bucket.iter().copied().enumerate());
    }
    ranked.sort_unstable_by_key(|&(round, i)| (round, &groups[i].group_id));
    ranked.into_iter().take(limit).map(|(_, i)| i).collect()
}

fn key(g: &DedupGroup, tz: i32) -> String {
    let mut hash = Sha1::new();
    hash.update(tz.to_le_bytes());
    let mut items: Vec<_> = g.items.iter().collect();
    items.sort_by_key(|m| &m.immich_asset_id);
    for item in items {
        hash.update(
            serde_json::to_vec(&(
                &item.immich_asset_id,
                &item.expected,
                item.taken_at,
                item.tz_offset_seconds,
                &item.original_filename,
            ))
            .unwrap(),
        );
    }
    format!(
        "original-v1:{}:{}",
        g.group_id,
        hex::encode(hash.finalize())
    )
}

pub(super) fn failed(g: &DedupGroup) -> bool {
    g.tier == "T1" && !matches!(g.audit.as_str(), "pending" | "verified" | "live")
}
// Only an EXIF timestamp with an explicit offset can contradict the
// library timestamp. A filename can be an export date, not the capture date.
fn time_confidence(e: &OriginalEvidence, library: i64) -> &'static str {
    let Some(t) = e.original_time else {
        return "uncertain";
    };
    if e.offset.is_none() {
        return "assumed";
    }
    if library <= 0 {
        return "uncertain";
    }
    if t.abs_diff(library) > 60 {
        return "conflict";
    }
    match e.filename_time {
        Some(name) if name.abs_diff(t) <= 60 => "trusted",
        Some(_) => "filename",
        None => "uncertain",
    }
}

// One set of checks for the preview, explanation and final live recheck.
fn batch_blocker(g: &DedupGroup, a: &OriginalAudit) -> Option<&'static str> {
    if a.status != "verified" || a.members.len() != g.items.len() {
        Some("尚未核实所有原图")
    } else if g.protected || !g.conflicts.is_empty() {
        Some("有受保护的照片或信息不一致")
    } else if g.items.len() != 2 {
        Some("组内超过两个文件")
    } else if !a.padding_only {
        Some("两个文件还有其他差异，请对比拍摄信息和编辑记录")
    } else if !g.metadata_complete {
        Some("收藏、描述、位置或标签信息不全")
    } else if g.time_span_seconds != 0 {
        Some("图库里的拍摄时间不同")
    } else if g.items[0].original_filename != g.items[1].original_filename {
        Some("文件名不同")
    } else if g.items.iter().any(|m| m.has_time_anomaly)
        || !a.members.iter().all(|m| m.confidence == "trusted")
    {
        Some("拍摄时间还需要确认")
    } else {
        None
    }
}

fn refresh_times(g: &DedupGroup, a: &mut OriginalAudit) {
    // Cached evidence is stored in asset ID order, independent of keep preferences.
    let mut items: Vec<_> = g.items.iter().collect();
    items.sort_by_key(|m| &m.immich_asset_id);
    for (item, e) in items.into_iter().zip(&mut a.members) {
        e.confidence = time_confidence(e, item.taken_at).into();
    }
}

pub(super) fn classify(
    g: &mut DedupGroup,
    db: &HashMap<String, DedupAssetRow>,
    saved: &HashMap<String, String>,
    tz: i32,
    max_mib: usize,
) {
    g.grade = if g.protected || !g.conflicts.is_empty() {
        "X"
    } else if g.tier == "T0" {
        "S"
    } else if g.tier == "T1" {
        "B"
    } else {
        "C"
    }
    .into();
    if g.tier != "T1" {
        return;
    }
    if g.protected {
        g.audit = "live".into();
        return;
    }
    for item in &mut g.items {
        item.expected = db.get(&item.immich_asset_id).and_then(|r| {
            let p = r.payload_sha1.as_ref()?;
            let valid = |s: &str| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit());
            (r.payload_keys == 1 && !r.payload_skipped && valid(&r.raw_sha1) && valid(p))
                .then(|| (r.raw_sha1.clone(), p.clone()))
        });
    }
    if g.items.iter().any(|m| m.expected.is_none()) {
        g.audit = "invalid_index".into();
        g.grade = "X".into();
        return;
    }
    g.audit = "pending".into();
    if let Some(mut a) = saved
        .get(&key(g, tz))
        .and_then(|s| serde_json::from_str::<OriginalAudit>(s).ok())
    {
        refresh_times(g, &mut a);
        if a.status != "verified" || a.members.len() != g.items.len() {
            g.grade = "X".into();
        } else if let Some(reason) = batch_blocker(g, &a) {
            if g.grade == "B" {
                g.manual_reason = Some(reason.into());
            }
        } else {
            g.grade = "A".into();
        }
        // V4/V5 used a fixed 32 MiB cap. Do not repeatedly enqueue files
        // that already exceeded the current cap ahead of untried groups.
        g.retry_limit = a.status == "over_limit" && a.exceeded_mib.unwrap_or(32) < max_mib;
        g.audit = a.status;
        g.differences = a.differences;
        let mut members: Vec<_> = g.items.iter_mut().collect();
        members.sort_by(|a, b| a.immich_asset_id.cmp(&b.immich_asset_id));
        for (item, info) in members.into_iter().zip(a.members) {
            item.evidence = Some(info);
        }
    }
}

// Follow marker boundaries, including byte stuffing and multiple scans. Never truncate
// the file at the first FF D9 inside a thumbnail or treat appended motion data as padding.
// Compare metadata by complete segment content. Never persist the digests,
// XML, vendor field names or field values in the diagnostic report.
#[derive(Default)]
struct Segments {
    hashes: BTreeMap<&'static str, Sha1>,
    categories: std::collections::BTreeSet<&'static str>,
    packets: usize,
}
impl Segments {
    fn add(&mut self, marker: u8, body: &[u8]) {
        let name = match marker {
            0xe1 if body.starts_with(b"http://ns.adobe.com/") => {
                self.packets += 1;
                if self.packets <= 8 {
                    self.xmp(body)
                } else {
                    self.categories.insert("分片过多");
                }
                "XMP 内容"
            }
            0xe1 if body.starts_with(b"Exif\0\0") => "EXIF 段",
            0xe2 if body.starts_with(b"ICC_PROFILE\0") => "ICC 色彩配置",
            0xfe => "JPEG 注释",
            0xe0..=0xef => "其他 APP 段",
            _ => return,
        };
        let hash = self.hashes.entry(name).or_default();
        hash.update([marker]);
        hash.update((body.len() as u64).to_be_bytes());
        hash.update(body);
    }

    fn xmp(&mut self, body: &[u8]) {
        let doc = body
            .strip_prefix(b"http://ns.adobe.com/xap/1.0/\0")
            .and_then(|xml| std::str::from_utf8(xml).ok())
            .and_then(|xml| {
                roxmltree::Document::parse_with_options(
                    xml.trim_matches('\0'),
                    roxmltree::ParsingOptions {
                        allow_dtd: false,
                        nodes_limit: 4096,
                        ..Default::default()
                    },
                )
                .ok()
            });
        let Some(doc) = doc else {
            self.categories.insert("扩展或解析失败");
            return;
        };
        for node in doc.descendants().filter(|n| n.is_element()) {
            for (ns, key) in std::iter::once((node.tag_name().namespace(), node.tag_name().name()))
                .chain(node.attributes().map(|a| (a.namespace(), a.name())))
            {
                let label = match key {
                    "xmpmeta" | "RDF" | "Description" | "Bag" | "Seq" | "Alt" | "li" | "about"
                    | "lang" | "parseType" => continue,
                    "CreatorTool" | "Software" | "toolkit" | "xmptk" | "History"
                    | "softwareAgent" => "软件或历史",
                    "CreateDate" | "ModifyDate" | "MetadataDate" | "DateTimeOriginal"
                    | "DateCreated" | "OffsetTimeOriginal" => "时间",
                    "Orientation" => "方向",
                    "Rating"
                    | "Label"
                    | "subject"
                    | "title"
                    | "description"
                    | "HierarchicalSubject" => "评分或描述",
                    k if k.starts_with("GPS") => "位置",
                    k if k.starts_with("Crop")
                        || ns == Some("http://ns.adobe.com/camera-raw-settings/1.0/") =>
                    {
                        "编辑参数"
                    }
                    _ => "其他字段",
                };
                self.categories.insert(label);
            }
        }
    }

    fn finish(self) -> BTreeMap<&'static str, String> {
        self.hashes
            .into_iter()
            .map(|(key, h)| (key, hex::encode(h.finalize())))
            .collect()
    }
}

fn jpeg_start(bytes: &[u8], mut segments: Option<&mut Segments>) -> Result<usize, &'static str> {
    let mut pos = 2;
    let mut start = 2;
    let mut scan = false;
    let mut seen_scan = false;
    while pos < bytes.len() {
        if scan {
            pos += bytes[pos..]
                .iter()
                .position(|&b| b == 255)
                .ok_or("jpeg_truncated")?;
        }
        if bytes[pos] != 255 {
            return Err("jpeg_marker");
        }
        let prefix = pos;
        while bytes.get(pos) == Some(&255) {
            pos += 1;
        }
        let marker = *bytes.get(pos).ok_or("jpeg_truncated")?;
        pos += 1;
        if scan && matches!(marker, 0 | 0xd0..=0xd7) {
            continue;
        }
        if marker == 0xd9 {
            if pos != bytes.len() {
                return Err(if bytes[pos..].windows(4).any(|w| w == b"ftyp") {
                    "motion_video"
                } else {
                    "jpeg_trailer"
                });
            }
            return if seen_scan {
                Ok(start)
            } else {
                Err("jpeg_no_scan")
            };
        }
        if matches!(marker, 0 | 0xd0..=0xd8) {
            return Err("jpeg_marker");
        }
        if marker == 1 {
            continue;
        }
        scan = marker == 0xda;
        seen_scan |= scan;
        let len = u16::from_be_bytes(
            bytes
                .get(pos..pos + 2)
                .ok_or("jpeg_truncated")?
                .try_into()
                .unwrap(),
        ) as usize;
        if len < 2 || pos + len > bytes.len() {
            return Err("jpeg_segment");
        }
        let body = &bytes[pos + 2..pos + len];
        if marker == 0xe2 && body.starts_with(b"MPF\0") {
            return Err("jpeg_mpf");
        }
        if marker == 0xe1
            && [b"MotionPhoto".as_slice(), b"MicroVideo", b"video/mp4"]
                .iter()
                .any(|s| body.windows(s.len()).any(|w| w == *s))
        {
            return Err("motion_metadata");
        }
        if let Some(s) = segments.as_deref_mut() {
            s.add(marker, body);
        }
        pos += len;
        if prefix == start && marker == 0xfe && body.iter().all(|&b| b == 0 || b == 32) {
            start = pos;
        }
    }
    Err("jpeg_truncated")
}
pub(super) fn structure(bytes: &[u8]) -> Result<usize, &'static str> {
    if bytes.starts_with(b"\xff\xd8") {
        return jpeg_start(bytes, None);
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("format");
    }
    let mut p = 8;
    let mut image = false;
    while p + 12 <= bytes.len() {
        let n = u32::from_be_bytes(bytes[p..p + 4].try_into().unwrap()) as usize;
        let tag = &bytes[p + 4..p + 8];
        if p == 8 && (tag != b"IHDR" || n != 13) {
            return Err("png_header");
        }
        if tag == b"acTL" {
            return Err("animated_png");
        }
        if tag == b"IDAT" && n > 0 {
            image = true;
        }
        p += n + 12;
        if tag == b"IEND" {
            return if p == bytes.len() && image && n == 0 {
                Ok(0)
            } else {
                Err("png_trailer")
            };
        }
    }
    Err("png_truncated")
}

struct Inspection {
    hashes: BTreeMap<&'static str, String>,
    evidence: OriginalEvidence,
    fields: Vec<Option<String>>,
    normalized: String,
}
fn inspect(
    bytes: &[u8],
    digest: &str,
    item: &DedupAssetItem,
    tz: i32,
) -> Result<Inspection, &'static str> {
    let (raw, payload) = item.expected.as_ref().ok_or("invalid_index")?;
    if !digest.eq_ignore_ascii_case(raw) {
        return Err("raw_mismatch");
    }
    let mut segments = Segments::default();
    let start = if bytes.starts_with(b"\xff\xd8") {
        jpeg_start(bytes, Some(&mut segments))?
    } else {
        structure(bytes)?
    };
    let mut xmp_bytes = 0;
    let actual = crate::exifnorm::inspect_payload(bytes, |kind, n| {
        if kind == "jpeg_xmp" {
            xmp_bytes += n
        }
    })
    .ok_or("payload_unsupported")?;
    if !actual.eq_ignore_ascii_case(payload) {
        return Err("payload_mismatch");
    }
    use exif::{In, Tag};
    let exif = exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .ok();
    let fields: Vec<_> = [
        Tag::Make,
        Tag::Model,
        Tag::LensModel,
        Tag::ExposureTime,
        Tag::FNumber,
        Tag::PhotographicSensitivity,
        Tag::FocalLength,
        Tag::DateTimeOriginal,
        Tag::OffsetTimeOriginal,
        Tag::Orientation,
    ]
    .iter()
    .map(|&tag| {
        exif.as_ref()?
            .get_field(tag, In::PRIMARY)
            .map(|f| f.display_value().to_string().trim_matches('"').to_owned())
    })
    .collect();
    let offset = fields[8]
        .as_deref()
        .and_then(crate::exifnorm::parse_tz_offset);
    let effective = offset.unwrap_or(tz);
    let original_time = fields[7]
        .as_ref()
        .and_then(|s| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y:%m:%d %H:%M:%S"))
                .ok()
        })
        .map(|d| d.and_utc().timestamp() - i64::from(effective));
    let filename_time = crate::exifnorm::parse_filename_timestamp_with_rule(
        &item.original_filename,
        effective,
        Utc::now().timestamp(),
    )
    .filter(|m| !m.is_export_time)
    .map(|m| m.timestamp);
    let mut evidence = OriginalEvidence {
        xmp_categories: segments.categories.iter().map(|s| s.to_string()).collect(),
        xmp_bytes,
        original_time,
        offset,
        filename_time,
        confidence: String::new(),
        camera_fields: fields[..7].iter().flatten().count(),
    };
    evidence.confidence = time_confidence(&evidence, item.taken_at).into();
    Ok(Inspection {
        hashes: segments.finish(),
        evidence,
        fields,
        normalized: hex::encode(Sha1::digest(&bytes[start..])),
    })
}

impl SyncEngine {
    async fn inspect_original(
        &self,
        item: &DedupAssetItem,
        background: bool,
    ) -> Result<Inspection, &'static str> {
        let permit = tokio::time::timeout(Duration::from_secs(30), self.media_slot())
            .await
            .map_err(|_| "busy")?
            .map_err(|_| "busy")?;
        let read = async {
            let resp = self
                .immich
                .download_original(&item.immich_asset_id)
                .await
                .map_err(|_| "read_error")?;
            audit_body::receive(
                resp,
                self.config.audit_max_mib * 1024 * 1024,
                &self.config.temp_dir(),
                background.then_some(&self.audit.downloaded),
            )
            .await
        };
        let (body, digest) = tokio::time::timeout(Duration::from_secs(120), read)
            .await
            .map_err(|_| "timeout")??;
        let item = item.clone();
        let tz = self.config.default_tz_offset_seconds;
        // Never abandon a blocking parser on a network timeout and start a second copy.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            body.inspect(|bytes| inspect(bytes, &digest, &item, tz))
        })
        .await
        .map_err(|_| "inspect_error")?
    }

    async fn audit_group(&self, g: &DedupGroup, retry: bool) -> AppResult<OriginalAudit> {
        let mut a = OriginalAudit {
            status: "verified".into(),
            ..Default::default()
        };
        let mut checks = Vec::new();
        let mut items: Vec<_> = g.items.iter().collect();
        items.sort_by_key(|m| &m.immich_asset_id);
        for m in items {
            let mut result = self.inspect_original(m, retry).await;
            if retry {
                for seconds in [1, 3] {
                    if !matches!(result, Err("busy" | "timeout" | "read_error"))
                        || self.audit.pause.load(Ordering::Acquire)
                    {
                        break;
                    }
                    self.audit.retries.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    result = self.inspect_original(m, retry).await;
                }
            }
            match result {
                Ok(result) => checks.push(result),
                Err(reason) => {
                    if reason == "over_limit" {
                        a.exceeded_mib = Some(self.config.audit_max_mib);
                    }
                    a.status = reason.into();
                    break;
                }
            }
        }
        if a.status == "verified" {
            let first = &checks[0];
            for (i, label) in [
                "厂商",
                "型号",
                "镜头",
                "曝光",
                "光圈",
                "ISO",
                "焦距",
                "原始时间",
                "原始时区",
                "方向",
            ]
            .iter()
            .enumerate()
            {
                if checks.iter().any(|c| c.fields[i] != first.fields[i]) {
                    a.differences.push(label.to_string());
                }
            }
            if checks
                .iter()
                .any(|c| c.evidence.xmp_bytes != first.evidence.xmp_bytes)
            {
                a.differences.push("XMP 长度".into());
            }
            for name in [
                "XMP 内容",
                "EXIF 段",
                "ICC 色彩配置",
                "JPEG 注释",
                "其他 APP 段",
            ] {
                if checks
                    .iter()
                    .any(|c| c.hashes.get(name) != first.hashes.get(name))
                {
                    a.differences.push(name.into());
                }
            }
            a.padding_only = checks.iter().all(|c| c.normalized == first.normalized);
            a.members = checks.into_iter().map(|c| c.evidence).collect();
        }
        self.store.set_meta(
            &key(g, self.config.default_tz_offset_seconds),
            &serde_json::to_string(&a).map_err(|e| AppError::Internal(e.to_string()))?,
        )?;
        Ok(a)
    }

    pub(super) async fn ensure_originals(&self, g: &DedupGroup) -> AppResult<()> {
        let a = self.audit_group(g, false).await?;
        if a.status != "verified" {
            return Err(AppError::Conflict(format!("原图复核未通过：{}", a.status)));
        }
        if g.grade == "A"
            && let Some(reason) = batch_blocker(g, &a)
        {
            return Err(AppError::Conflict(format!("无法分批处理：{reason}")));
        }
        Ok(())
    }

    pub(super) fn audit_running(&self) -> bool {
        self.audit.progress.lock().unwrap().running
    }

    pub(crate) fn audit_status(&self) -> Value {
        let p = self.audit.progress.lock().unwrap();
        json!({"total":p.total,"done":p.done,"blocked":p.blocked,"running":p.running,
            "outcomes":p.outcomes,"mode":p.mode,"stop_reason":p.stop_reason,"max_mib":self.config.audit_max_mib,
            "elapsed":p.started.map_or(p.elapsed,|t|t.elapsed().as_secs()),
            "downloaded":self.audit.downloaded.load(Ordering::Relaxed),
            "stalled":self.audit.stalled.load(Ordering::Acquire),
            "retries":self.audit.retries.load(Ordering::Relaxed),
            "phase":self.audit.phase.load(Ordering::Relaxed)})
    }

    pub(crate) fn control_audit(
        self: &Arc<Self>,
        scan: &str,
        action: &str,
        count: usize,
        filters: Option<DedupFilters>,
        continuous: bool,
        delay_ms: u64,
    ) -> AppResult<Value> {
        if action == "pause" {
            self.audit.pause.store(true, Ordering::Release);
            return Ok(self.audit_status());
        }
        if !matches!(action, "start" | "retry" | "retry_limit")
            || !(1..=500).contains(&count)
            || delay_ms > 5000
        {
            return Err(AppError::BadRequest(
                "每批 1–500 组，间隔上限 5000 ms".into(),
            ));
        }
        let guard = self
            .maintenance_lock
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Conflict("维护任务运行中".into()))?;
        let cache = self
            .dedup_cache
            .read()
            .unwrap()
            .clone()
            .filter(|c| c.id == scan && Utc::now().timestamp() - c.scanned_at <= 900)
            .ok_or_else(|| AppError::Conflict("请刷新分组".into()))?;
        if self.audit_running() {
            return Err(AppError::Conflict("已有复核任务".into()));
        }
        // Retain a single immutable snapshot. Queue positions, not cloned groups.
        let positions: Vec<usize> = filters
            .as_ref()
            .map(|f| filter_positions(&cache.groups, f))
            .unwrap_or_else(|| (0..cache.groups.len()).collect());
        let queue = queue(
            &cache.groups,
            positions,
            action,
            if continuous { usize::MAX } else { count },
        );
        if queue.is_empty() {
            let msg = if action == "retry_limit" {
                "当前范围没有可重试的超限组，已在当前或更高上限复核过的组会跳过"
            } else {
                "当前范围没有符合条件的 T1 组"
            };
            return Err(AppError::BadRequest(msg.into()));
        }
        let total = queue.len();
        *self.audit.progress.lock().unwrap() = Progress {
            total,
            started: Some(std::time::Instant::now()),
            running: true,
            mode: match action {
                "retry_limit" => "retry_limit",
                "retry" => "retry",
                _ => "stratified",
            },
            ..Default::default()
        };
        self.audit.downloaded.store(0, Ordering::Relaxed);
        self.audit.retries.store(0, Ordering::Relaxed);
        self.audit.stalled.store(false, Ordering::Release);
        self.audit.pause.store(false, Ordering::Release);
        self.store.dedup_event("audit_start", total, 0, 0);
        self.dedup_cache.write().unwrap().take();
        drop(guard);
        let engine = self.clone();
        tokio::spawn(async move {
            struct Finish<'a>(&'a Runtime);
            impl Drop for Finish<'_> {
                fn drop(&mut self) {
                    let mut p = self.0.progress.lock().unwrap();
                    p.running = false;
                    p.elapsed = p.started.take().map_or(0, |t| t.elapsed().as_secs());
                }
            }
            let _finish = Finish(&engine.audit);
            let mut done = 0;
            let mut blocked = 0;
            let mut event = "audit_pause";
            let mut unavailable = 0;
            for i in queue {
                if engine.audit.pause.load(Ordering::Acquire) {
                    break;
                }
                let guard = engine.maintenance_lock.lock().await;
                if engine.audit.pause.load(Ordering::Acquire) {
                    break;
                }
                let result = engine.audit_group(&cache.groups[i], true).await;
                engine.dedup_cache.write().unwrap().take();
                drop(guard);
                let Ok(a) = result else {
                    event = "audit_error";
                    break;
                };
                done += 1;
                blocked += usize::from(a.status != "verified");
                {
                    let mut p = engine.audit.progress.lock().unwrap();
                    p.done = done;
                    p.blocked = blocked;
                    *p.outcomes.entry(outcome(&a.status)).or_default() += 1;
                }
                if a.status == "temp_error" {
                    event = "audit_storage_error";
                    break;
                }
                if done == total {
                    event = "audit_end";
                    break;
                }
                if matches!(a.status.as_str(), "read_error" | "busy" | "timeout") {
                    unavailable += 1;
                    if unavailable >= 3 {
                        engine.audit.stalled.store(true, Ordering::Release);
                        event = "audit_unavailable";
                        break;
                    }
                } else {
                    unavailable = 0;
                }
                if done.is_multiple_of(count) {
                    engine
                        .store
                        .dedup_event("audit_progress", total, done, blocked);
                }
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await
                } else {
                    tokio::task::yield_now().await;
                }
            }
            engine.audit.progress.lock().unwrap().stop_reason = Some(event);
            engine.store.dedup_event(event, total, done, blocked);
        });
        Ok(self.audit_status())
    }
}

#[cfg(test)]
mod tests {
    use super::structure;
    #[test]
    fn time_needs_a_known_zone_and_keeps_filename_disagreements_separate() {
        use super::*;
        let mut e = OriginalEvidence {
            original_time: Some(100000),
            filename_time: Some(100000),
            ..Default::default()
        };
        assert_eq!(time_confidence(&e, 128800), "assumed");
        assert_eq!(time_confidence(&e, 100000), "assumed");
        e.offset = Some(0);
        assert_eq!(time_confidence(&e, 100060), "trusted");
        assert_eq!(time_confidence(&e, 99939), "conflict");
        assert_eq!(time_confidence(&e, 128800), "conflict");
        e.filename_time = Some(128800);
        assert_eq!(time_confidence(&e, 100000), "filename");
        e.original_time = None;
        assert_eq!(time_confidence(&e, 100000), "uncertain");
    }

    #[test]
    fn queue_balances_strata_and_limits_retries_to_explicit_scope() {
        use super::*;
        let make = |id: &str, status: &str, size: i64, name: &str, span: u64| -> DedupGroup {
            serde_json::from_value(json!({
                "group_id":id,"grade":"B","retry_limit":id=="6","audit":status,"differences":[],"conflicts":[],
                "metadata_complete":true,"protected":false,"tier":"T1","rule":"payload",
                "time_span_seconds":span,"match_reason":"","media_type":"IMAGE","keep_asset_id":"a",
                "trash_asset_ids":["b"],"reclaimable_bytes":size,"albums_to_migrate":[],
                "items":[{"immich_asset_id":"a","original_filename":name,"media_type":"IMAGE","file_size":size,
                "width":100,"height":100,"taken_at":100,"tz_offset_seconds":0,"exif_status":"OK",
                "albums":[],"has_time_anomaly":false,"keep":true,"decision_reason":"","reason_code":"",
                "time_confidence":0,"exif_fields":0}]
            })).unwrap()
        };
        let groups = vec![
            make("0", "pending", 50_000_000, "a.jpg", 0),
            make("1", "pending", 50_000_000, "a.jpg", 0),
            make("2", "pending", 50_000_000, "a.jpg", 0),
            make("3", "pending", 1000, "a.jpg", 0),
            make("4", "pending", 1000, "a.png", 0),
            make("5", "pending", 1000, "a.jpg", 28800),
            make("6", "over_limit", 50_000_000, "a.jpg", 0),
            make("7", "jpeg_mpf", 10, "a.jpg", 0),
            make("8", "timeout", 10, "a.jpg", 0),
            make("9", "live", 10, "a.jpg", 0),
            make("10", "over_limit", 200_000_000, "a.jpg", 0),
        ];
        let mut old = OriginalAudit {
            members: vec![OriginalEvidence {
                original_time: Some(28900),
                confidence: "conflict".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        refresh_times(&groups[0], &mut old);
        assert_eq!(old.members[0].confidence, "assumed");
        let all = || (0..groups.len()).collect();
        assert_eq!(queue(&groups, all(), "start", 4), vec![0, 3, 4, 5]);
        assert_eq!(queue(&groups, all(), "start", 100), vec![0, 3, 4, 5, 1, 2]);
        assert_eq!(queue(&groups, all(), "retry_limit", 20), vec![6]);
        assert!(queue(&groups, vec![7, 8], "retry_limit", 20).is_empty());
        assert_eq!(queue(&groups, all(), "retry", 20), vec![6, 8]);
        assert_eq!(outcome("jpeg_mpf"), "protected_media");
        assert_eq!(outcome("raw_mismatch"), "invalid");
    }

    #[test]
    fn xmp_differences_are_detected_without_exporting_values() {
        let parse = |value: &str| {
            let mut s = super::Segments::default();
            let body = format!(
                "http://ns.adobe.com/xap/1.0/\0<root CreatorTool='private' Rating='{value}' GPSLatitude='secret'/>"
            );
            s.add(0xe1, body.as_bytes());
            assert!(s.categories.contains("位置"));
            assert!(s.categories.contains("评分或描述"));
            assert!(!format!("{:?}", s.categories).contains("secret"));
            s.finish()
        };
        assert_ne!(parse("1"), parse("2"));
        let mut invalid = super::Segments::default();
        invalid.add(
            0xe1,
            b"http://ns.adobe.com/xap/1.0/\0<!DOCTYPE x [<!ENTITY a 'b'>]><x>&a;</x>",
        );
        assert!(invalid.categories.contains("扩展或解析失败"));
    }
    #[test]
    fn reject_motion_trailers_and_incomplete_streams() {
        let plain = [255, 216, 255, 218, 0, 2, 42, 255, 0, 255, 217];
        assert_eq!(structure(&plain), Ok(2));
        assert_eq!(structure(&plain[..8]), Err("jpeg_truncated"));
        assert_eq!(
            structure(&[plain.as_slice(), b"suffix"].concat()),
            Err("jpeg_trailer")
        );
        assert_eq!(
            structure(&[plain.as_slice(), b"ftyp"].concat()),
            Err("motion_video")
        );
        assert_eq!(structure(&[255, 216, 255, 225, 0, 1]), Err("jpeg_segment"));
        assert_eq!(
            structure(&[&[255, 216, 255, 225, 0, 13][..], b"MotionPhoto"].concat()),
            Err("motion_metadata")
        );
        assert_eq!(
            structure(&[&[255, 216, 255, 226, 0, 6][..], b"MPF\0"].concat()),
            Err("jpeg_mpf")
        );
    }
}
