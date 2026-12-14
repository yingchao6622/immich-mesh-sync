use super::*;
use crate::models::{OriginalAudit, OriginalEvidence};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

const MAX_BYTES: usize = 32 * 1024 * 1024;
#[derive(Default)]
pub(crate) struct Runtime {
    pause: AtomicBool,
    progress: Mutex<(usize, usize, usize, bool)>,
    pub(super) preview: Mutex<Option<(String, String)>>,
    pub(super) phase: AtomicUsize,
    pub(in crate::syncengine) sources: Mutex<Option<super::Sources>>,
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
fn eligible(g: &DedupGroup, a: &OriginalAudit) -> bool {
    a.padding_only
        && a.status == "verified"
        && g.items.len() == 2
        && g.metadata_complete
        && g.conflicts.is_empty()
        && !g.protected
        && g.time_span_seconds == 0
        && g.items[0].original_filename == g.items[1].original_filename
        && g.items.iter().all(|m| !m.has_time_anomaly)
        && a.members.iter().all(|m| m.confidence == "trusted")
}
pub(super) fn classify(
    g: &mut DedupGroup,
    db: &HashMap<String, DedupAssetRow>,
    saved: &HashMap<String, String>,
    tz: i32,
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
    if let Some(a) = saved
        .get(&key(g, tz))
        .and_then(|s| serde_json::from_str::<OriginalAudit>(s).ok())
    {
        if a.status != "verified" || a.members.len() != g.items.len() {
            g.grade = "X".into();
        } else if eligible(g, &a) {
            g.grade = "A".into();
        }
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
fn jpeg_start(bytes: &[u8]) -> Result<usize, &'static str> {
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
        pos += len;
        if prefix == start && marker == 0xfe && body.iter().all(|&b| b == 0 || b == 32) {
            start = pos;
        }
    }
    Err("jpeg_truncated")
}
pub(super) fn structure(bytes: &[u8]) -> Result<usize, &'static str> {
    if bytes.starts_with(b"\xff\xd8") {
        return jpeg_start(bytes);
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
    evidence: OriginalEvidence,
    fields: Vec<Option<String>>,
    normalized: String,
}
fn inspect(bytes: &[u8], item: &DedupAssetItem, tz: i32) -> Result<Inspection, &'static str> {
    let (raw, payload) = item.expected.as_ref().ok_or("invalid_index")?;
    if !hex::encode(Sha1::digest(bytes)).eq_ignore_ascii_case(raw) {
        return Err("raw_mismatch");
    }
    let start = structure(bytes)?;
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
    let confidence = match (original_time, filename_time) {
        (Some(a), Some(b))
            if a.abs_diff(b) <= 60 && a.abs_diff(item.taken_at) <= 60 && offset.is_some() =>
        {
            "trusted"
        }
        (Some(a), _) if a.abs_diff(item.taken_at) > 60 => "conflict",
        (_, Some(b)) if b.abs_diff(item.taken_at) > 60 => "conflict",
        _ => "uncertain",
    };
    let evidence = OriginalEvidence {
        xmp_bytes,
        original_time,
        offset,
        filename_time,
        confidence: confidence.into(),
        camera_fields: fields[..7].iter().flatten().count(),
    };
    Ok(Inspection {
        evidence,
        fields,
        normalized: hex::encode(Sha1::digest(&bytes[start..])),
    })
}

impl SyncEngine {
    async fn inspect_original(&self, item: &DedupAssetItem) -> Result<Inspection, &'static str> {
        let read = async {
            let permit = self.media_slot().await.map_err(|_| "busy")?;
            let resp = self
                .immich
                .download_original(&item.immich_asset_id)
                .await
                .map_err(|_| "read_error")?;
            let bytes =
                crate::immich::bounded_body(resp, MAX_BYTES)
                    .await
                    .map_err(|e| match e {
                        AppError::BadRequest(_) => "over_limit",
                        _ => "read_error",
                    })?;
            let item = item.clone();
            let tz = self.config.default_tz_offset_seconds;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                inspect(&bytes, &item, tz)
            })
            .await
            .map_err(|_| "inspect_error")?
        };
        tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .map_err(|_| "timeout")?
    }

    async fn audit_group(&self, g: &DedupGroup) -> AppResult<OriginalAudit> {
        let mut a = OriginalAudit {
            status: "verified".into(),
            ..Default::default()
        };
        let mut checks = Vec::new();
        let mut items: Vec<_> = g.items.iter().collect();
        items.sort_by_key(|m| &m.immich_asset_id);
        for m in items {
            match self.inspect_original(m).await {
                Ok(result) => checks.push(result),
                Err(reason) => {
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
        let a = self.audit_group(g).await?;
        if a.status != "verified" || (g.grade == "A" && !eligible(g, &a)) {
            return Err(AppError::Conflict(format!("原图复核未通过：{}", a.status)));
        }
        Ok(())
    }

    pub(crate) fn audit_status(&self) -> Value {
        let (total, done, blocked, running) = *self.audit.progress.lock().unwrap();
        json!({"total":total,"done":done,"blocked":blocked,"running":running,
            "phase":self.audit.phase.load(Ordering::Relaxed)})
    }

    pub(crate) fn control_audit(
        self: &Arc<Self>,
        scan: &str,
        action: &str,
        count: usize,
    ) -> AppResult<Value> {
        if action == "pause" {
            self.audit.pause.store(true, Ordering::Release);
            return Ok(self.audit_status());
        }
        if !matches!(action, "start" | "retry") || !(1..=500).contains(&count) {
            return Err(AppError::BadRequest("每批 1–500 组".into()));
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
        let groups: Vec<_> = cache
            .groups
            .iter()
            .filter(|g| {
                g.tier == "T1"
                    && !g.protected
                    && if action == "retry" {
                        failed(g) && g.audit != "invalid_index"
                    } else {
                        g.audit == "pending"
                    }
            })
            .take(count)
            .cloned()
            .collect();
        if groups.is_empty() {
            return Err(AppError::BadRequest("当前没有符合条件的 T1 组".into()));
        }
        *self.audit.progress.lock().unwrap() = (groups.len(), 0, 0, true);
        self.audit.pause.store(false, Ordering::Release);
        self.dedup_cache.write().unwrap().take();
        let engine = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            struct Finish<'a>(&'a Runtime);
            impl Drop for Finish<'_> {
                fn drop(&mut self) {
                    self.0.progress.lock().unwrap().3 = false;
                }
            }
            let _finish = Finish(&engine.audit);
            for g in &groups {
                if engine.audit.pause.load(Ordering::Acquire) {
                    break;
                }
                let result = engine.audit_group(g).await;
                let mut p = engine.audit.progress.lock().unwrap();
                p.1 += 1;
                p.2 += usize::from(!result.as_ref().is_ok_and(|r| r.status == "verified"));
                if result.is_err() {
                    break;
                }
            }
        });
        Ok(self.audit_status())
    }
}

#[cfg(test)]
mod tests {
    use super::structure;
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
