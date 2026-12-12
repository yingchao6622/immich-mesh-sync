use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::OnceLock;

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use exif::{In, Reader, Tag};
use regex::Regex;

use crate::models::{ExifStatus, MediaType};

const MIN_VALID_EPOCH: i64 = 631_152_000; // 1990-01-01T00:00:00Z
const MAX_FUTURE_SKEW_SECS: i64 = 48 * 3600;
const EIGHT_HOURS_SECS: i64 = 8 * 3600;
const EIGHT_HOURS_TOLERANCE_SECS: i64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTime {
    pub canonical_taken_at: i64,
    /// Explicit EXIF timezone offset in seconds (`Some(0)` = explicit UTC+00:00, `None` = no EXIF timezone).
    pub tz_offset_seconds: Option<i32>,
    pub exif_status: ExifStatus,
}

/// Resolve canonical capture time with priority:
/// 1. Valid image EXIF DateTimeOriginal (+ OffsetTimeOriginal)
/// 2. Video 8-hour UTC/local shift calibration against device timestamp
/// 3. Filename timestamp pattern (screenshots, WeChat/QQ exports)
/// 4. Source device gallery timestamp fallback
pub fn normalize_capture_time(
    file_path: &Path,
    original_filename: &str,
    media_type: MediaType,
    device_taken_at: i64,
    device_modified_at: i64,
    container_or_immich_ts: Option<i64>,
    default_tz_offset_seconds: i32,
) -> NormalizedTime {
    let now = Utc::now().timestamp();

    if media_type == MediaType::Image {
        if let Some((epoch, explicit_offset)) =
            read_exif_taken_at(file_path, default_tz_offset_seconds, now)
        {
            return NormalizedTime {
                canonical_taken_at: epoch,
                tz_offset_seconds: explicit_offset,
                exif_status: ExifStatus::Ok,
            };
        }

        if let Some(ts) = parse_filename_timestamp(original_filename, default_tz_offset_seconds, now)
        {
            return NormalizedTime {
                canonical_taken_at: ts,
                tz_offset_seconds: None,
                exif_status: ExifStatus::MissingExif,
            };
        }

        let fallback = pick_fallback(device_taken_at, device_modified_at, now);
        return NormalizedTime {
            canonical_taken_at: fallback,
            tz_offset_seconds: None,
            exif_status: ExifStatus::MissingExif,
        };
    }

    // Video handling: detect common Android/HarmonyOS +8h local-as-UTC metadata bug
    let device_ref = pick_fallback(device_taken_at, device_modified_at, now);
    if let Some(container_ts) = container_or_immich_ts
        && is_plausible_epoch(container_ts, now)
    {
        let diff = container_ts - device_ref;
        if (diff.abs() - EIGHT_HOURS_SECS).abs() <= EIGHT_HOURS_TOLERANCE_SECS {
            return NormalizedTime {
                canonical_taken_at: device_ref,
                tz_offset_seconds: None,
                exif_status: ExifStatus::VideoTzShifted,
            };
        }
        return NormalizedTime {
            canonical_taken_at: container_ts,
            tz_offset_seconds: None,
            exif_status: ExifStatus::Ok,
        };
    }

    if let Some(ts) = parse_filename_timestamp(original_filename, default_tz_offset_seconds, now) {
        return NormalizedTime {
            canonical_taken_at: ts,
            tz_offset_seconds: None,
            exif_status: ExifStatus::Ok,
        };
    }

    NormalizedTime {
        canonical_taken_at: device_ref,
        tz_offset_seconds: None,
        exif_status: ExifStatus::Ok,
    }
}

fn is_plausible_epoch(ts: i64, now: i64) -> bool {
    ts >= MIN_VALID_EPOCH && ts <= now + MAX_FUTURE_SKEW_SECS
}

fn pick_fallback(taken_at: i64, modified_at: i64, now: i64) -> i64 {
    if is_plausible_epoch(taken_at, now) {
        taken_at
    } else if is_plausible_epoch(modified_at, now) {
        modified_at
    } else {
        now
    }
}

fn read_exif_taken_at(
    file_path: &Path,
    default_tz_offset_seconds: i32,
    now: i64,
) -> Option<(i64, Option<i32>)> {
    let file = File::open(file_path).ok()?;
    let mut reader = BufReader::new(file);
    let exif = Reader::new().read_from_container(&mut reader).ok()?;

    let dt_field = exif
        .get_field(Tag::DateTimeOriginal, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::DateTimeDigitized, In::PRIMARY))
        .or_else(|| exif.get_field(Tag::DateTime, In::PRIMARY))?;

    let dt_str = dt_field.display_value().to_string();
    let cleaned = dt_str.trim().trim_matches('"');

    let naive = NaiveDateTime::parse_from_str(cleaned, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(cleaned, "%Y:%m:%d %H:%M:%S"))
        .ok()?;

    let explicit_offset = exif
        .get_field(Tag::OffsetTimeOriginal, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::OffsetTimeDigitized, In::PRIMARY))
        .or_else(|| exif.get_field(Tag::OffsetTime, In::PRIMARY))
        .and_then(|f| parse_tz_offset(f.display_value().to_string().trim().trim_matches('"')));

    let effective_offset = explicit_offset.unwrap_or(default_tz_offset_seconds);
    let offset = FixedOffset::east_opt(effective_offset)?;
    let dt: DateTime<FixedOffset> = offset.from_local_datetime(&naive).single()?;
    let epoch = dt.timestamp();
    if is_plausible_epoch(epoch, now) {
        Some((epoch, explicit_offset))
    } else {
        None
    }
}

/// Parse an EXIF or Immich numeric timezone offset string into seconds east of UTC.
/// Supports `"Z"`, `"UTC"`, `"GMT"`, `"Etc/UTC"`, `"UTC+8"`, `"UTC+08:00"`, `"UTC-5:30"`,
/// `"+08:00"`, `"+0800"`, `"-05:00"`, `"+00:00"`, etc.
pub fn parse_tz_offset(s: &str) -> Option<i32> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("Z")
        || trimmed.eq_ignore_ascii_case("UTC")
        || trimmed.eq_ignore_ascii_case("GMT")
        || trimmed.eq_ignore_ascii_case("Etc/UTC")
        || trimmed.eq_ignore_ascii_case("Etc/GMT")
    {
        return Some(0);
    }
    let body = if trimmed.len() > 3
        && (trimmed[..3].eq_ignore_ascii_case("UTC") || trimmed[..3].eq_ignore_ascii_case("GMT"))
    {
        trimmed[3..].trim()
    } else {
        trimmed
    };
    if body.len() < 2 {
        return None;
    }
    let sign = match &body[0..1] {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let rest = &body[1..];
    let (h_str, m_str) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
        (&rest[0..2], &rest[2..4])
    } else if (rest.len() == 1 || rest.len() == 2) && rest.bytes().all(|b| b.is_ascii_digit()) {
        (rest, "0")
    } else {
        return None;
    };
    let hours: i32 = h_str.parse().ok()?;
    let mins: i32 = m_str.parse().ok()?;
    if hours > 14 || mins >= 60 {
        return None;
    }
    Some(sign * (hours * 3600 + mins * 60))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilenameTimeMatch {
    pub timestamp: i64,
    pub rule: &'static str,
}

pub fn parse_filename_timestamp(
    filename: &str,
    default_tz_offset_seconds: i32,
    now: i64,
) -> Option<i64> {
    parse_filename_timestamp_with_rule(filename, default_tz_offset_seconds, now).map(|m| m.timestamp)
}

pub fn parse_filename_timestamp_with_rule(
    filename: &str,
    default_tz_offset_seconds: i32,
    now: i64,
) -> Option<FilenameTimeMatch> {
    static RE_DATETIME: OnceLock<Regex> = OnceLock::new();
    static RE_COMPACT_14: OnceLock<Regex> = OnceLock::new();
    static RE_EPOCH_MS: OnceLock<Regex> = OnceLock::new();
    static RE_EPOCH_SEC: OnceLock<Regex> = OnceLock::new();

    let re_dt = RE_DATETIME.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9])(?P<y>(?:199\d|20[0-3]\d))[-_.]?(?P<m>0[1-9]|1[0-2])[-_.]?(?P<d>0[1-9]|[12]\d|3[01])[-_ T](?P<H>[01]\d|2[0-3])[-_.:]?(?P<M>[0-5]\d)[-_.:]?(?P<S>[0-5]\d)")
            .expect("valid datetime regex")
    });

    if let Some(caps) = re_dt.captures(filename) {
        let s = format!(
            "{}-{}-{} {}:{}:{}",
            &caps["y"], &caps["m"], &caps["d"], &caps["H"], &caps["M"], &caps["S"]
        );
        let lower = filename.to_ascii_lowercase();
        let is_pixel = lower.starts_with("pxl_");
        let effective_tz = if is_pixel { 0 } else { default_tz_offset_seconds };
        if let Ok(naive) = NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S")
            && let Some(offset) = FixedOffset::east_opt(effective_tz)
            && let Some(dt) = offset.from_local_datetime(&naive).single()
        {
            let epoch = dt.timestamp();
            if is_plausible_epoch(epoch, now) {
                let rule = if is_pixel {
                    "Pixel UTC 文件名时间"
                } else if lower.contains("screenshot") {
                    "截图文件名时间"
                } else if lower.starts_with("vid_") || lower.starts_with("mov_") {
                    "视频文件名时间"
                } else {
                    "文件名日期时间"
                };
                return Some(FilenameTimeMatch {
                    timestamp: epoch,
                    rule,
                });
            }
        }
    }

    // Compact 14-digit YYYYMMDDHHMMSS (e.g. QQ图片20230501123045.jpg, DJI_20230501123045_0001_D.JPG)
    let re_c14 = RE_COMPACT_14.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9])(?P<y>(?:199\d|20[0-3]\d))(?P<m>0[1-9]|1[0-2])(?P<d>0[1-9]|[12]\d|3[01])(?P<H>[01]\d|2[0-3])(?P<M>[0-5]\d)(?P<S>[0-5]\d)(?:[^0-9]|$)")
            .expect("valid compact 14 regex")
    });
    if let Some(caps) = re_c14.captures(filename) {
        let s = format!(
            "{}-{}-{} {}:{}:{}",
            &caps["y"], &caps["m"], &caps["d"], &caps["H"], &caps["M"], &caps["S"]
        );
        if let Ok(naive) = NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S")
            && let Some(offset) = FixedOffset::east_opt(default_tz_offset_seconds)
            && let Some(dt) = offset.from_local_datetime(&naive).single()
        {
            let epoch = dt.timestamp();
            if is_plausible_epoch(epoch, now) {
                let lower = filename.to_ascii_lowercase();
                let rule = if lower.contains("qq") {
                    "QQ 文件名时间"
                } else {
                    "14位紧凑日期文件名"
                };
                return Some(FilenameTimeMatch {
                    timestamp: epoch,
                    rule,
                });
            }
        }
    }

    let re_ms = RE_EPOCH_MS.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9])(1[0-9]{12})(?:[^0-9]|$)").expect("valid epoch ms regex")
    });
    if let Some(caps) = re_ms.captures(filename)
        && let Ok(ms) = caps[1].parse::<i64>()
    {
        let secs = ms / 1000;
        if is_plausible_epoch(secs, now) {
            let lower = filename.to_ascii_lowercase();
            let rule = if lower.contains("mmexport")
                || lower.contains("wx_camera")
                || lower.contains("micromsg")
            {
                "微信毫秒时间戳"
            } else {
                "13位毫秒时间戳"
            };
            return Some(FilenameTimeMatch {
                timestamp: secs,
                rule,
            });
        }
    }

    let re_sec = RE_EPOCH_SEC.get_or_init(|| {
        Regex::new(r"(?i)(?:mmexport|wx_camera_|micromsg\.|wechatimg|qq_|ts[_-])(1[0-9]{9})(?:[^0-9]|$)").expect("valid epoch sec regex")
    });
    if let Some(caps) = re_sec.captures(filename)
        && let Ok(secs) = caps[1].parse::<i64>()
        && is_plausible_epoch(secs, now)
    {
        return Some(FilenameTimeMatch {
            timestamp: secs,
            rule: "10位秒级时间戳",
        });
    }

    None
}

/// Format timezone offset seconds as "+08:00" / "-05:00"
pub fn format_tz_offset(tz_offset_seconds: i32) -> String {
    let sign = if tz_offset_seconds >= 0 { '+' } else { '-' };
    let abs = tz_offset_seconds.abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    format!("{sign}{hours:02}:{mins:02}")
}

/// Format a UTC epoch timestamp as an RFC3339 datetime string with explicit timezone offset,
/// e.g. `2024-05-01T12:34:56+08:00`, suitable for Immich `PUT /api/assets/{id}`.
pub fn format_rfc3339_with_offset(epoch_secs: i64, tz_offset_seconds: i32) -> Option<String> {
    let offset = FixedOffset::east_opt(tz_offset_seconds)?;
    let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0)?.with_timezone(&offset);
    Some(dt.to_rfc3339())
}

/// Losslessly inject an APP1 EXIF segment containing DateTimeOriginal, DateTimeDigitized,
/// and OffsetTimeOriginal right after JPEG SOI (0xFF 0xD8) without modifying any pixel scan data.
/// Returns `Some(patched_bytes)` if input is a JPEG without an existing APP1 Exif header;
/// returns `None` if not a JPEG or if an Exif APP1 segment already exists.
pub fn inject_jpeg_exif_lossless(
    jpeg_bytes: &[u8],
    canonical_taken_at: i64,
    tz_offset_seconds: i32,
) -> Option<Vec<u8>> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return None;
    }

    // Check if an Exif APP1 marker already exists before SOS (0xFF 0xDA)
    let mut pos = 2usize;
    while pos + 4 <= jpeg_bytes.len() {
        if jpeg_bytes[pos] != 0xFF {
            break;
        }
        let marker = jpeg_bytes[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([jpeg_bytes[pos + 2], jpeg_bytes[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > jpeg_bytes.len() {
            break;
        }
        if marker == 0xE1 && seg_len >= 8 && &jpeg_bytes[pos + 4..pos + 10] == b"Exif\0\0" {
            return None; // Already has Exif APP1
        }
        pos += 2 + seg_len;
    }

    let tiff = build_minimal_exif_tiff(canonical_taken_at, tz_offset_seconds)?;

    let app1_payload_len = 6 + tiff.len(); // "Exif\0\0" + tiff
    let app1_total_len = (2 + app1_payload_len) as u16;

    let mut out = Vec::with_capacity(jpeg_bytes.len() + 2 + app1_total_len as usize);
    out.extend_from_slice(&jpeg_bytes[0..2]); // SOI FF D8
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&app1_total_len.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg_bytes[2..]);
    Some(out)
}

/// Losslessly inject a standard PNG `eXIf` chunk (PNG Extensions 1.5.0 / EXIF 2.31) containing
/// DateTimeOriginal, DateTimeDigitized, and OffsetTimeOriginal immediately after `IHDR` without
/// re-encoding pixel data. Returns `None` if input is not a valid PNG or already has an `eXIf` chunk.
pub fn inject_png_exif_lossless(
    png_bytes: &[u8],
    canonical_taken_at: i64,
    tz_offset_seconds: i32,
) -> Option<Vec<u8>> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png_bytes.len() < 33 || &png_bytes[0..8] != PNG_SIG {
        return None;
    }

    let mut pos = 8usize;
    let mut ihdr_end: Option<usize> = None;
    while pos + 12 <= png_bytes.len() {
        let len = u32::from_be_bytes([
            png_bytes[pos],
            png_bytes[pos + 1],
            png_bytes[pos + 2],
            png_bytes[pos + 3],
        ]) as usize;
        let chunk_type = &png_bytes[pos + 4..pos + 8];
        let next = pos.checked_add(12)?.checked_add(len)?;
        if next > png_bytes.len() {
            return None;
        }
        if chunk_type == b"IHDR" && ihdr_end.is_none() {
            ihdr_end = Some(next);
        } else if chunk_type == b"eXIf" {
            return None; // Already has PNG eXIf chunk
        } else if chunk_type == b"IEND" {
            break;
        }
        pos = next;
    }

    let insert_at = ihdr_end?;
    let tiff = build_minimal_exif_tiff(canonical_taken_at, tz_offset_seconds)?;
    let crc = crc32_ieee(&[b"eXIf".as_slice(), tiff.as_slice()]);

    let mut out = Vec::with_capacity(png_bytes.len() + 12 + tiff.len());
    out.extend_from_slice(&png_bytes[..insert_at]);
    out.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
    out.extend_from_slice(b"eXIf");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png_bytes[insert_at..]);
    Some(out)
}

fn build_minimal_exif_tiff(canonical_taken_at: i64, tz_offset_seconds: i32) -> Option<Vec<u8>> {
    let offset = FixedOffset::east_opt(tz_offset_seconds)?;
    let dt = DateTime::<Utc>::from_timestamp(canonical_taken_at, 0)?.with_timezone(&offset);
    let dt_str = format!("{}\0", dt.format("%Y:%m:%d %H:%M:%S")); // 20 bytes
    let tz_str = format!("{}\0", format_tz_offset(tz_offset_seconds)); // 7 bytes

    // Build Little-Endian TIFF container:
    // [0..8]   TIFF Header: "II", 0x002A, offset to IFD0 = 8
    // [8..26]  IFD0: count=1, entry(ExifIFDPointer 0x8769, LONG, 1, offset=26), next_ifd=0
    // [26..68] ExifIFD: count=3 (2 + 3*12 + 4 = 42 bytes => ends at 68)
    //          - 0x9003 DateTimeOriginal  (ASCII, 20 bytes) @ 68
    //          - 0x9004 DateTimeDigitized (ASCII, 20 bytes) @ 88
    //          - 0x9011 OffsetTimeOriginal (ASCII, 7 bytes) @ 108
    // [68..115] String values
    let mut tiff = Vec::with_capacity(120);
    // TIFF header
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());

    // IFD0 @ 8
    tiff.extend_from_slice(&1u16.to_le_bytes());
    // Tag 0x8769 (ExifIFDPointer), type 4 (LONG), count 1, value 26
    tiff.extend_from_slice(&0x8769u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    // Next IFD offset = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());
    debug_assert_eq!(tiff.len(), 26);

    let val_dto_offset = 68u32;
    let val_dtd_offset = val_dto_offset + dt_str.len() as u32;
    let val_tz_offset = val_dtd_offset + dt_str.len() as u32;

    // ExifIFD @ 26 (3 entries in ascending tag order)
    tiff.extend_from_slice(&3u16.to_le_bytes());
    // 0x9003 DateTimeOriginal
    tiff.extend_from_slice(&0x9003u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    tiff.extend_from_slice(&(dt_str.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&val_dto_offset.to_le_bytes());
    // 0x9004 DateTimeDigitized
    tiff.extend_from_slice(&0x9004u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    tiff.extend_from_slice(&(dt_str.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&val_dtd_offset.to_le_bytes());
    // 0x9011 OffsetTimeOriginal
    tiff.extend_from_slice(&0x9011u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    tiff.extend_from_slice(&(tz_str.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&val_tz_offset.to_le_bytes());
    // Next IFD = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());
    debug_assert_eq!(tiff.len(), 68);

    // String payload
    tiff.extend_from_slice(dt_str.as_bytes());
    tiff.extend_from_slice(dt_str.as_bytes());
    tiff.extend_from_slice(tz_str.as_bytes());
    Some(tiff)
}

fn crc32_ieee(slices: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for slice in slices {
        for &b in *slice {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            }
        }
    }
    !crc
}

/// Computes a metadata-stripped SHA-1 over the compressed image payload for JPEG and PNG files.
///
/// - **JPEG (`FF D8`)**: Skips `APP0..APP15` (`FF E0..FF EF`, including EXIF/XMP/JFIF/ICC) and
///   `COM` (`FF FE`) comment segments, hashing `DQT`/`SOF`/`DHT`/`DRI` and `SOS..EOI`.
/// - **PNG (`\x89PNG\r\n\x1a\n`)**: Skips `eXIf`, `tEXt`, `iTXt`, `zTXt`, `tIME`, and `pHYs`
///   metadata chunks, hashing image chunks (`IHDR`, `PLTE`, `IDAT`, `IEND`, etc.).
///
/// Two copies of the same photo where one had EXIF stripped or losslessly repaired produce
/// the exact same payload SHA-1 with cryptographic zero-false-positive precision.
pub fn compute_image_payload_sha1(bytes: &[u8]) -> Option<String> {
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return compute_jpeg_payload_sha1(bytes);
    }
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        return compute_png_payload_sha1(bytes);
    }
    None
}

pub fn compute_image_payload_sha1_file(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > 80 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    compute_image_payload_sha1(&bytes)
}

fn compute_jpeg_payload_sha1(bytes: &[u8]) -> Option<String> {
    use sha1::{Digest, Sha1};

    let mut hasher = Sha1::new();
    hasher.update(b"JPEG:");

    let mut pos = 2usize;
    let mut hashed_any = false;

    while pos < bytes.len() {
        // Seek next 0xFF marker prefix
        if bytes[pos] != 0xFF {
            return None;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        // EOI (End of Image)
        if marker == 0xD9 {
            hasher.update([0xFF, 0xD9]);
            hashed_any = true;
            break;
        }
        // Standalone markers with no length payload (RST0..RST7, TEM)
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0x00 {
            continue;
        }
        // SOS (Start of Scan): hash SOS header + entire entropy-coded scan stream to end
        if marker == 0xDA {
            // Trim trailing garbage after final EOI if present
            let mut end = bytes.len();
            while end >= pos + 2 && !(bytes[end - 2] == 0xFF && bytes[end - 1] == 0xD9) {
                end -= 1;
            }
            if end < pos + 2 {
                end = bytes.len();
            }
            hasher.update([0xFF, 0xDA]);
            hasher.update(&bytes[pos..end]);
            hashed_any = true;
            break;
        }

        if pos + 2 > bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return None;
        }

        // Skip APP0..APP15 (EXIF/XMP/JFIF/ICC) and COM (comment) metadata segments
        let is_metadata_seg = (0xE0..=0xEF).contains(&marker) || marker == 0xFE;
        if !is_metadata_seg {
            hasher.update([0xFF, marker]);
            hasher.update(&bytes[pos..pos + seg_len]);
            hashed_any = true;
        }
        pos += seg_len;
    }

    if !hashed_any {
        return None;
    }
    Some(hex::encode(hasher.finalize()))
}

fn compute_png_payload_sha1(bytes: &[u8]) -> Option<String> {
    use sha1::{Digest, Sha1};

    let mut hasher = Sha1::new();
    hasher.update(b"PNG:");

    let mut pos = 8usize;
    let mut hashed_ihdr = false;

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        let next_pos = data_end.checked_add(4)?;
        if next_pos > bytes.len() {
            return None;
        }

        let is_metadata_chunk = matches!(
            chunk_type,
            b"eXIf" | b"tEXt" | b"iTXt" | b"zTXt" | b"tIME" | b"pHYs"
        );
        if !is_metadata_chunk {
            if chunk_type == b"IHDR" {
                hashed_ihdr = true;
            }
            hasher.update(chunk_type);
            hasher.update(&bytes[data_start..data_end]);
        }

        pos = next_pos;
        if chunk_type == b"IEND" {
            break;
        }
    }

    if !hashed_ihdr {
        return None;
    }
    Some(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_filename_timestamp_parsing() {
        let now = Utc::now().timestamp();
        let ts1 = parse_filename_timestamp("Screenshot_20250615_143022.png", 28800, now).unwrap();
        let expected1 = FixedOffset::east_opt(28800)
            .unwrap()
            .with_ymd_and_hms(2025, 6, 15, 14, 30, 22)
            .unwrap()
            .timestamp();
        assert_eq!(ts1, expected1);

        let ts2 = parse_filename_timestamp("mmexport1732360000123.jpg", 28800, now).unwrap();
        assert_eq!(ts2, 1732360000);

        // Google Pixel PXL_ filenames are always UTC even when default_tz = +08:00
        let pxl = parse_filename_timestamp_with_rule("PXL_20250615_063022123.jpg", 28800, now).unwrap();
        let expected_pxl = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2025, 6, 15, 6, 30, 22)
            .unwrap()
            .timestamp();
        assert_eq!(pxl.timestamp, expected_pxl);
        assert_eq!(pxl.rule, "Pixel UTC 文件名时间");

        // Bare 10-digit IDs / QQ numbers must NOT match as epoch timestamps
        assert!(parse_filename_timestamp("1523456789.jpg", 28800, now).is_none());

        // Prefixed 10-digit epoch seconds MUST still match
        let wx10 = parse_filename_timestamp("mmexport1732360000.jpg", 28800, now).unwrap();
        assert_eq!(wx10, 1732360000);

        // Leading digit attached to YYYYMMDD_HHMMSS must NOT match
        assert!(parse_filename_timestamp("920230501_123045.jpg", 28800, now).is_none());

        // QQ 14-digit compact datetime
        let qq = parse_filename_timestamp_with_rule("QQ图片20220815143000.jpg", 28800, now).unwrap();
        assert_eq!(qq.rule, "QQ 文件名时间");
    }

    #[test]
    fn test_lossless_jpeg_exif_injection_roundtrip() {
        // Minimal valid JPEG skeleton (SOI + EOI)
        let minimal_jpeg = vec![0xFF, 0xD8, 0xFF, 0xD9];
        let target_epoch = FixedOffset::east_opt(28800)
            .unwrap()
            .with_ymd_and_hms(2025, 10, 1, 20, 15, 30)
            .unwrap()
            .timestamp();

        let patched = inject_jpeg_exif_lossless(&minimal_jpeg, target_epoch, 28800)
            .expect("should inject APP1 EXIF");

        // Verify roundtrip read with kamadak-exif
        let mut cursor = Cursor::new(&patched);
        let exif = Reader::new()
            .read_from_container(&mut cursor)
            .expect("kamadak-exif should parse injected EXIF");

        let dto = exif
            .get_field(Tag::DateTimeOriginal, In::PRIMARY)
            .unwrap()
            .display_value()
            .to_string();
        assert!(dto.contains("2025-10-01 20:15:30") || dto.contains("2025:10:01 20:15:30"));

        let tz = exif
            .get_field(Tag::OffsetTimeOriginal, In::PRIMARY)
            .unwrap()
            .display_value()
            .to_string();
        assert!(tz.contains("+08:00"));

        // Re-injecting on an already-EXIF JPEG returns None
        assert!(inject_jpeg_exif_lossless(&patched, target_epoch, 28800).is_none());

        // Metadata-stripped payload SHA-1 MUST match between bare JPEG and EXIF-injected JPEG!
        assert_eq!(
            compute_image_payload_sha1(&minimal_jpeg),
            compute_image_payload_sha1(&patched)
        );
    }

    #[test]
    fn test_lossless_png_exif_injection_roundtrip() {
        // Minimal valid PNG skeleton (Signature + 13-byte IHDR + 0-byte IEND)
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let ihdr_data: [u8; 13] = [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0];
        png.extend_from_slice(&(ihdr_data.len() as u32).to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&ihdr_data);
        png.extend_from_slice(&crc32_ieee(&[b"IHDR", &ihdr_data]).to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&crc32_ieee(&[b"IEND"]).to_be_bytes());

        let target_epoch = FixedOffset::east_opt(28800)
            .unwrap()
            .with_ymd_and_hms(2025, 8, 15, 19, 22, 10)
            .unwrap()
            .timestamp();

        let patched = inject_png_exif_lossless(&png, target_epoch, 28800)
            .expect("should inject PNG eXIf chunk");

        let mut cursor = Cursor::new(&patched);
        let exif = Reader::new()
            .read_from_container(&mut cursor)
            .expect("kamadak-exif should parse injected PNG eXIf chunk");

        let dto = exif
            .get_field(Tag::DateTimeOriginal, In::PRIMARY)
            .unwrap()
            .display_value()
            .to_string();
        assert!(dto.contains("2025-08-15 19:22:10") || dto.contains("2025:08:15 19:22:10"));

        let tz = exif
            .get_field(Tag::OffsetTimeOriginal, In::PRIMARY)
            .unwrap()
            .display_value()
            .to_string();
        assert!(tz.contains("+08:00"));

        // Re-injecting on a PNG that already has eXIf returns None
        assert!(inject_png_exif_lossless(&patched, target_epoch, 28800).is_none());

        // Metadata-stripped payload SHA-1 MUST match between bare PNG and eXIf-injected PNG!
        assert_eq!(
            compute_image_payload_sha1(&png),
            compute_image_payload_sha1(&patched)
        );
    }

    #[test]
    fn test_video_8h_timezone_shift_detection() {
        let device_ts = 1732360000;
        let shifted_container_ts = device_ts + 8 * 3600; // Local +8 written as UTC
        let res = normalize_capture_time(
            Path::new("/nonexistent.mp4"),
            "VID_001.mp4",
            MediaType::Video,
            device_ts,
            device_ts,
            Some(shifted_container_ts),
            28800,
        );
        assert_eq!(res.canonical_taken_at, device_ts);
        assert_eq!(res.exif_status, ExifStatus::VideoTzShifted);
        assert_eq!(res.tz_offset_seconds, None);
    }

    #[test]
    fn test_explicit_tz_offset_parsing_and_zero_utc() {
        assert_eq!(parse_tz_offset("Z"), Some(0));
        assert_eq!(parse_tz_offset("UTC"), Some(0));
        assert_eq!(parse_tz_offset("UTC+0"), Some(0));
        assert_eq!(parse_tz_offset("+00:00"), Some(0));
        assert_eq!(parse_tz_offset("UTC+8"), Some(28800));
        assert_eq!(parse_tz_offset("UTC+08:00"), Some(28800));
        assert_eq!(parse_tz_offset("UTC-5:30"), Some(-(5 * 3600 + 30 * 60)));
        assert_eq!(parse_tz_offset("+0900"), Some(32400));
        assert_eq!(parse_tz_offset(""), None);
        assert_eq!(parse_tz_offset("Asia/Shanghai"), None);

        // Explicit UTC+00:00 EXIF JPEG must yield Some(0), NOT None or default +08:00
        let minimal_jpeg: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9,
        ];
        let london_epoch = 1718452800; // 2024-06-15T12:00:00Z
        let patched = inject_jpeg_exif_lossless(&minimal_jpeg, london_epoch, 0)
            .expect("should inject UTC+00:00 EXIF");
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), &patched).unwrap();

        let norm = normalize_capture_time(
            tmp.path(),
            "LONDON.jpg",
            MediaType::Image,
            0,
            0,
            None,
            28800,
        );
        assert_eq!(norm.canonical_taken_at, london_epoch);
        assert_eq!(norm.tz_offset_seconds, Some(0));
        assert_eq!(norm.exif_status, ExifStatus::Ok);
    }
}
