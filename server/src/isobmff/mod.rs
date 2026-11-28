//! Pure-Rust zero-transcode ISOBMFF / QuickTime (`.mov`) to ISO MP4 (`.mp4`) remuxer.
//!
//! Used to convert Apple iOS Live Photo `.mov` companion videos into standards-compliant,
//! faststart ISO BMFF `.mp4` files playable natively as:
//! - HarmonyOS `PhotoSubtype.MOVING_PHOTO` (`VIDEO_RESOURCE`)
//! - Android Motion Photo 1.0 (XMP `Container:Directory` + appended MP4)
//!
//! Zero pixel/audio re-encoding: compressed H.264/HEVC video frames and AAC audio frames are
//! copied verbatim while stripping Apple QuickTime timed metadata (`meta`/`mebx`/`tmcd`) tracks,
//! normalizing QuickTime `mp4a` V1/V2 (`wave` -> `esds`) sound sample entries into ISO V0 `mp4a`,
//! normalizing QuickTime `colr(nclc)` into ISO `colr(nclx)`, and placing `moov` before `mdat`
//! (`faststart`). Typical execution time for a 2–3s Live Photo video is < 10 ms.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemuxOutcome {
    /// Input was already a clean faststart ISO BMFF MP4 with only audio/video tracks.
    Passthrough(Vec<u8>),
    /// Input was losslessly remuxed (no re-encoding) into a clean faststart ISO BMFF MP4.
    Remuxed(Vec<u8>),
}

impl RemuxOutcome {
    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Passthrough(b) | Self::Remuxed(b) => b,
        }
    }

    pub fn was_remuxed(&self) -> bool {
        matches!(self, Self::Remuxed(_))
    }
}

#[derive(Debug, Clone, Copy)]
struct BoxSpan {
    box_type: [u8; 4],
    start: usize,
    payload_start: usize,
    end: usize,
}

impl BoxSpan {
    fn payload<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.payload_start..self.end]
    }

    fn raw<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.start..self.end]
    }
}

fn parse_boxes(data: &[u8], start: usize, end: usize) -> Result<Vec<BoxSpan>, String> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end {
        if end - pos < 8 {
            // Ignore trailing zero padding (< 8 bytes) occasionally left by cameras
            if data[pos..end].iter().all(|&b| b == 0) {
                break;
            }
            return Err(format!("truncated ISOBMFF box header at offset {pos}"));
        }
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let box_type = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let (box_end, payload_start) = match size32 {
            0 => (end, pos + 8),
            1 => {
                if end - pos < 16 {
                    return Err(format!("truncated 64-bit box header at offset {pos}"));
                }
                let size64 = u64::from_be_bytes([
                    data[pos + 8],
                    data[pos + 9],
                    data[pos + 10],
                    data[pos + 11],
                    data[pos + 12],
                    data[pos + 13],
                    data[pos + 14],
                    data[pos + 15],
                ]);
                let size_usize = usize::try_from(size64)
                    .map_err(|_| format!("box size overflow at offset {pos}"))?;
                if size_usize < 16 {
                    return Err(format!("invalid 64-bit box size {size_usize} at offset {pos}"));
                }
                let box_end = pos
                    .checked_add(size_usize)
                    .ok_or_else(|| format!("box end overflow at offset {pos}"))?;
                (box_end, pos + 16)
            }
            n => {
                let size_usize = n as usize;
                if size_usize < 8 {
                    return Err(format!("invalid box size {size_usize} at offset {pos}"));
                }
                let box_end = pos
                    .checked_add(size_usize)
                    .ok_or_else(|| format!("box end overflow at offset {pos}"))?;
                (box_end, pos + 8)
            }
        };
        if box_end > end {
            return Err(format!(
                "box {:?} at {pos} extends past container boundary ({box_end} > {end})",
                String::from_utf8_lossy(&box_type)
            ));
        }
        out.push(BoxSpan {
            box_type,
            start: pos,
            payload_start,
            end: box_end,
        });
        pos = box_end;
    }
    Ok(out)
}

fn find_box(boxes: &[BoxSpan], fourcc: &[u8; 4]) -> Option<BoxSpan> {
    boxes.iter().copied().find(|b| &b.box_type == fourcc)
}

fn write_box(buf: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    let total = 8usize + payload.len();
    if let Ok(sz32) = u32::try_from(total) {
        buf.extend_from_slice(&sz32.to_be_bytes());
        buf.extend_from_slice(fourcc);
    } else {
        let total64 = (16usize + payload.len()) as u64;
        buf.extend_from_slice(&1u32.to_be_bytes());
        buf.extend_from_slice(fourcc);
        buf.extend_from_slice(&total64.to_be_bytes());
    }
    buf.extend_from_slice(payload);
}

fn build_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    write_box(&mut out, fourcc, payload);
    out
}

fn build_ftyp_mp42() -> Vec<u8> {
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(b"mp42"); // major brand
    payload.extend_from_slice(&0u32.to_be_bytes()); // minor version
    payload.extend_from_slice(b"mp42");
    payload.extend_from_slice(b"isom");
    payload.extend_from_slice(b"iso2");
    payload.extend_from_slice(b"mp41");
    build_box(b"ftyp", &payload)
}

fn build_canonical_dinf() -> Vec<u8> {
    // url FullBox with flags = 0x000001 (self-contained)
    let url_box = build_box(b"url ", &[0, 0, 0, 1]);
    let mut dref_payload = Vec::with_capacity(8 + url_box.len());
    dref_payload.extend_from_slice(&[0, 0, 0, 0]); // version + flags
    dref_payload.extend_from_slice(&1u32.to_be_bytes()); // entry_count = 1
    dref_payload.extend_from_slice(&url_box);
    let dref_box = build_box(b"dref", &dref_payload);
    build_box(b"dinf", &dref_box)
}

fn build_normalized_hdlr(handler_type: &[u8; 4]) -> Vec<u8> {
    let name: &[u8] = if handler_type == b"vide" {
        b"VideoHandler\0"
    } else {
        b"SoundHandler\0"
    };
    let mut payload = Vec::with_capacity(24 + name.len());
    payload.extend_from_slice(&[0, 0, 0, 0]); // version + flags
    payload.extend_from_slice(&0u32.to_be_bytes()); // pre_defined (clear QuickTime "mhlr")
    payload.extend_from_slice(handler_type);
    payload.extend_from_slice(&[0u8; 12]); // reserved (clear QuickTime "appl")
    payload.extend_from_slice(name);
    build_box(b"hdlr", &payload)
}

fn read_u16_be(slice: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = slice.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_u32_be(slice: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_u64_be(slice: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn read_f64_be(slice: &[u8], off: usize) -> Option<f64> {
    let bytes: [u8; 8] = slice.get(off..off + 8)?.try_into().ok()?;
    Some(f64::from_be_bytes(bytes))
}

fn is_clean_iso_mp4(data: &[u8], top_boxes: &[BoxSpan]) -> bool {
    let Some(ftyp) = find_box(top_boxes, b"ftyp") else {
        return false;
    };
    let ftyp_payload = ftyp.payload(data);
    if ftyp_payload.len() < 4 {
        return false;
    }
    let major = &ftyp_payload[0..4];
    let iso_brand = matches!(
        major,
        b"isom" | b"iso2" | b"mp41" | b"mp42" | b"avc1" | b"M4V "
    );
    if !iso_brand {
        return false;
    }

    let Some(moov) = find_box(top_boxes, b"moov") else {
        return false;
    };
    let Some(mdat) = find_box(top_boxes, b"mdat") else {
        return false;
    };
    // Require faststart (moov before mdat) for Android/HarmonyOS players
    if moov.start > mdat.start {
        return false;
    }

    let Ok(moov_children) = parse_boxes(data, moov.payload_start, moov.end) else {
        return false;
    };
    let mut has_video = false;
    for child in &moov_children {
        if &child.box_type != b"trak" {
            continue;
        }
        let Ok(trak_children) = parse_boxes(data, child.payload_start, child.end) else {
            return false;
        };
        let Some(mdia) = find_box(&trak_children, b"mdia") else {
            return false;
        };
        let Ok(mdia_children) = parse_boxes(data, mdia.payload_start, mdia.end) else {
            return false;
        };
        let Some(hdlr) = find_box(&mdia_children, b"hdlr") else {
            return false;
        };
        let hdlr_p = hdlr.payload(data);
        if hdlr_p.len() < 12 {
            return false;
        }
        let handler = &hdlr_p[8..12];
        if handler == b"vide" {
            has_video = true;
        } else if handler == b"soun" {
            // Check whether mp4a uses QuickTime V1/V2 sound entry
            if let Some(minf) = find_box(&mdia_children, b"minf")
                && let Ok(minf_c) = parse_boxes(data, minf.payload_start, minf.end)
                && let Some(stbl) = find_box(&minf_c, b"stbl")
                && let Ok(stbl_c) = parse_boxes(data, stbl.payload_start, stbl.end)
                && let Some(stsd) = find_box(&stbl_c, b"stsd")
                && stsd.payload(data).len() >= 16
                && let Ok(entries) = parse_boxes(data, stsd.payload_start + 8, stsd.end)
            {
                for entry in entries {
                    if &entry.box_type == b"mp4a"
                        && let Some(ver) = read_u16_be(entry.payload(data), 8)
                        && ver != 0
                    {
                        return false;
                    }
                }
            }
        } else {
            // Contains non-AV metadata/subtitle/timecode track -> remux to strip it
            return false;
        }
    }
    has_video
}

#[derive(Debug, Clone, Copy)]
struct StscEntry {
    first_chunk: u32,
    samples_per_chunk: u32,
}

fn parse_stsc(payload: &[u8]) -> Result<Vec<StscEntry>, String> {
    if payload.len() < 8 {
        return Err("stsc box too short".to_string());
    }
    let count = read_u32_be(payload, 4).ok_or("stsc count")? as usize;
    let needed = 8usize
        .checked_add(count.checked_mul(12).ok_or("stsc overflow")?)
        .ok_or("stsc overflow")?;
    if payload.len() < needed {
        return Err("stsc entries truncated".to_string());
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * 12;
        let first_chunk = read_u32_be(payload, base).ok_or("stsc first_chunk")?;
        let samples_per_chunk = read_u32_be(payload, base + 4).ok_or("stsc samples_per_chunk")?;
        entries.push(StscEntry {
            first_chunk,
            samples_per_chunk,
        });
    }
    Ok(entries)
}

enum SampleSizes {
    Uniform { size: u32, count: u32 },
    Variable(Vec<u32>),
}

impl SampleSizes {
    fn total_samples(&self) -> usize {
        match self {
            Self::Uniform { count, .. } => *count as usize,
            Self::Variable(v) => v.len(),
        }
    }

    fn size_at(&self, idx: usize) -> Option<u32> {
        match self {
            Self::Uniform { size, count } => {
                if idx < *count as usize {
                    Some(*size)
                } else {
                    None
                }
            }
            Self::Variable(v) => v.get(idx).copied(),
        }
    }
}

fn parse_stsz(payload: &[u8]) -> Result<SampleSizes, String> {
    if payload.len() < 12 {
        return Err("stsz box too short".to_string());
    }
    let uniform = read_u32_be(payload, 4).ok_or("stsz uniform")?;
    let count = read_u32_be(payload, 8).ok_or("stsz count")?;
    if uniform != 0 {
        return Ok(SampleSizes::Uniform {
            size: uniform,
            count,
        });
    }
    let cnt = count as usize;
    let needed = 12usize
        .checked_add(cnt.checked_mul(4).ok_or("stsz overflow")?)
        .ok_or("stsz overflow")?;
    if payload.len() < needed {
        return Err("stsz table truncated".to_string());
    }
    let mut sizes = Vec::with_capacity(cnt);
    for i in 0..cnt {
        sizes.push(read_u32_be(payload, 12 + i * 4).ok_or("stsz entry")?);
    }
    Ok(SampleSizes::Variable(sizes))
}

fn parse_chunk_offsets(stbl_children: &[BoxSpan], data: &[u8]) -> Result<Vec<u64>, String> {
    if let Some(stco) = find_box(stbl_children, b"stco") {
        let p = stco.payload(data);
        if p.len() < 8 {
            return Err("stco box too short".to_string());
        }
        let count = read_u32_be(p, 4).ok_or("stco count")? as usize;
        let needed = 8usize
            .checked_add(count.checked_mul(4).ok_or("stco overflow")?)
            .ok_or("stco overflow")?;
        if p.len() < needed {
            return Err("stco entries truncated".to_string());
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            out.push(read_u32_be(p, 8 + i * 4).ok_or("stco entry")? as u64);
        }
        return Ok(out);
    }
    if let Some(co64) = find_box(stbl_children, b"co64") {
        let p = co64.payload(data);
        if p.len() < 8 {
            return Err("co64 box too short".to_string());
        }
        let count = read_u32_be(p, 4).ok_or("co64 count")? as usize;
        let needed = 8usize
            .checked_add(count.checked_mul(8).ok_or("co64 overflow")?)
            .ok_or("co64 overflow")?;
        if p.len() < needed {
            return Err("co64 entries truncated".to_string());
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            out.push(read_u64_be(p, 8 + i * 8).ok_or("co64 entry")?);
        }
        return Ok(out);
    }
    Err("track missing both stco and co64".to_string())
}

fn find_esds_recursive(data: &[u8], start: usize, end: usize) -> Option<Vec<u8>> {
    let children = parse_boxes(data, start, end).ok()?;
    for child in &children {
        if &child.box_type == b"esds" {
            return Some(child.raw(data).to_vec());
        }
    }
    for child in &children {
        if &child.box_type == b"wave"
            && let Some(found) = find_esds_recursive(data, child.payload_start, child.end)
        {
            return Some(found);
        }
    }
    None
}

fn transform_video_sample_entry(data: &[u8], entry: BoxSpan) -> Vec<u8> {
    let payload = entry.payload(data);
    // VisualSampleEntry fixed header is 78 bytes of payload (86 including 8-byte box header)
    if payload.len() < 78 {
        return entry.raw(data).to_vec();
    }
    let mut new_payload = Vec::with_capacity(payload.len() + 8);
    new_payload.extend_from_slice(&payload[0..78]);
    // Ensure data_reference_index = 1
    new_payload[6] = 0;
    new_payload[7] = 1;

    let allowed_children: HashSet<[u8; 4]> = HashSet::from([
        *b"avcC", *b"hvcC", *b"vpcC", *b"av1C", *b"esds", *b"pasp", *b"btrt", *b"fiel", *b"clap",
        *b"mdcv", *b"clli", *b"chnl",
    ]);

    if let Ok(children) = parse_boxes(data, entry.payload_start + 78, entry.end) {
        for child in children {
            if &child.box_type == b"colr" {
                let cp = child.payload(data);
                if cp.len() == 10 && &cp[0..4] == b"nclc" {
                    // Convert QuickTime nclc (10 bytes) -> ISO BMFF nclx (11 bytes, full_range=0)
                    let mut nclx = Vec::with_capacity(11);
                    nclx.extend_from_slice(b"nclx");
                    nclx.extend_from_slice(&cp[4..10]);
                    nclx.push(0x00);
                    write_box(&mut new_payload, b"colr", &nclx);
                } else if cp.len() >= 11 && &cp[0..4] == b"nclx" {
                    new_payload.extend_from_slice(child.raw(data));
                }
            } else if allowed_children.contains(&child.box_type) {
                new_payload.extend_from_slice(child.raw(data));
            }
        }
    }

    build_box(&entry.box_type, &new_payload)
}

fn transform_audio_sample_entry(data: &[u8], entry: BoxSpan) -> Result<Vec<u8>, String> {
    let payload = entry.payload(data);
    if payload.len() < 28 {
        return Err("audio sample entry too short".to_string());
    }

    if &entry.box_type != b"mp4a" {
        // Non-AAC ISO codecs (e.g. Opus, ac-3, ec-3): only accept V0 directly
        let ver = read_u16_be(payload, 8).unwrap_or(0);
        if ver == 0 {
            let mut copy = payload.to_vec();
            copy[6] = 0;
            copy[7] = 1;
            return Ok(build_box(&entry.box_type, &copy));
        }
        return Err(format!(
            "unsupported QuickTime V{ver} audio codec {:?}",
            String::from_utf8_lossy(&entry.box_type)
        ));
    }

    let version = read_u16_be(payload, 8).ok_or("mp4a version")?;
    let (channels, sample_rate_fixed, children_offset) = match version {
        0 => {
            let ch = read_u16_be(payload, 16).unwrap_or(2).clamp(1, 8);
            let sr = read_u32_be(payload, 24).unwrap_or(44100u32 << 16);
            (ch, sr, 28usize)
        }
        1 => {
            if payload.len() < 44 {
                return Err("QuickTime mp4a V1 entry truncated".to_string());
            }
            let ch = read_u16_be(payload, 16).unwrap_or(2).clamp(1, 8);
            let sr = read_u32_be(payload, 24).unwrap_or(44100u32 << 16);
            (ch, sr, 44usize)
        }
        2 => {
            if payload.len() < 64 {
                return Err("QuickTime mp4a V2 entry truncated".to_string());
            }
            let sr_f64 = read_f64_be(payload, 32).unwrap_or(44100.0);
            let sr_int = if sr_f64.is_finite() && sr_f64 > 0.0 && sr_f64 <= 65535.0 {
                sr_f64.round() as u32
            } else {
                44100u32
            };
            let ch_u32 = read_u32_be(payload, 40).unwrap_or(2);
            let ch = (ch_u32.clamp(1, 8)) as u16;
            (ch, sr_int << 16, 64usize)
        }
        other => {
            return Err(format!("unsupported mp4a SoundSampleEntry version {other}"));
        }
    };

    let esds = find_esds_recursive(data, entry.payload_start + children_offset, entry.end)
        .ok_or_else(|| "mp4a sample entry missing esds descriptor".to_string())?;

    // Canonical ISO 14496-14 mp4a Version 0 SoundSampleEntry (28 bytes payload + esds)
    let mut new_payload = Vec::with_capacity(28 + esds.len());
    new_payload.extend_from_slice(&[0u8; 6]); // reserved
    new_payload.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index = 1
    new_payload.extend_from_slice(&0u16.to_be_bytes()); // version = 0
    new_payload.extend_from_slice(&0u16.to_be_bytes()); // revision_level = 0
    new_payload.extend_from_slice(&0u32.to_be_bytes()); // vendor = 0
    new_payload.extend_from_slice(&channels.to_be_bytes()); // channelcount
    new_payload.extend_from_slice(&16u16.to_be_bytes()); // samplesize = 16
    new_payload.extend_from_slice(&0u16.to_be_bytes()); // pre_defined = 0
    new_payload.extend_from_slice(&0u16.to_be_bytes()); // reserved = 0
    new_payload.extend_from_slice(&sample_rate_fixed.to_be_bytes()); // samplerate 16.16
    new_payload.extend_from_slice(&esds);
    Ok(build_box(b"mp4a", &new_payload))
}

fn transform_stsd(data: &[u8], stsd: BoxSpan, is_video: bool) -> Result<Vec<u8>, String> {
    let payload = stsd.payload(data);
    if payload.len() < 8 {
        return Err("stsd box too short".to_string());
    }
    let entries = parse_boxes(data, stsd.payload_start + 8, stsd.end)?;
    if entries.is_empty() {
        return Err("stsd has no sample entries".to_string());
    }

    let mut rebuilt_entries = Vec::new();
    let mut entry_count = 0u32;
    for entry in entries {
        if is_video {
            rebuilt_entries.extend_from_slice(&transform_video_sample_entry(data, entry));
            entry_count += 1;
        } else {
            let audio_entry = transform_audio_sample_entry(data, entry)?;
            rebuilt_entries.extend_from_slice(&audio_entry);
            entry_count += 1;
        }
    }

    let mut new_payload = Vec::with_capacity(8 + rebuilt_entries.len());
    new_payload.extend_from_slice(&[0, 0, 0, 0]); // version + flags
    new_payload.extend_from_slice(&entry_count.to_be_bytes());
    new_payload.extend_from_slice(&rebuilt_entries);
    Ok(build_box(b"stsd", &new_payload))
}

struct PreparedTrack {
    is_video: bool,
    /// Track box bytes with a placeholder `stco` or `co64` table whose offsets will be patched
    /// once final `mdat` payload start offset is known.
    trak_bytes: Vec<u8>,
    /// Byte offset inside `trak_bytes` where the chunk offset entries array begins.
    chunk_table_entries_offset: usize,
    /// Relative offsets into the rebuilt `mdat` payload for each chunk in this track.
    chunk_rel_offsets: Vec<u64>,
    use_co64: bool,
}

fn prepare_track(
    data: &[u8],
    trak: BoxSpan,
    mdat_payload: &mut Vec<u8>,
    use_co64: bool,
) -> Result<Option<PreparedTrack>, String> {
    let trak_children = parse_boxes(data, trak.payload_start, trak.end)?;
    let Some(tkhd) = find_box(&trak_children, b"tkhd") else {
        return Ok(None);
    };
    let Some(mdia) = find_box(&trak_children, b"mdia") else {
        return Ok(None);
    };
    let mdia_children = parse_boxes(data, mdia.payload_start, mdia.end)?;
    let Some(mdhd) = find_box(&mdia_children, b"mdhd") else {
        return Ok(None);
    };
    let Some(hdlr) = find_box(&mdia_children, b"hdlr") else {
        return Ok(None);
    };
    let hdlr_p = hdlr.payload(data);
    if hdlr_p.len() < 12 {
        return Ok(None);
    }
    let handler_type: [u8; 4] = [hdlr_p[8], hdlr_p[9], hdlr_p[10], hdlr_p[11]];
    let is_video = match &handler_type {
        b"vide" => true,
        b"soun" => false,
        _ => return Ok(None), // Strip Apple meta / mebx / tmcd / text tracks
    };

    let Some(minf) = find_box(&mdia_children, b"minf") else {
        return Ok(None);
    };
    let minf_children = parse_boxes(data, minf.payload_start, minf.end)?;
    let Some(stbl) = find_box(&minf_children, b"stbl") else {
        return Ok(None);
    };
    let stbl_children = parse_boxes(data, stbl.payload_start, stbl.end)?;

    let Some(stsd) = find_box(&stbl_children, b"stsd") else {
        return Ok(None);
    };
    let Some(stts) = find_box(&stbl_children, b"stts") else {
        return Ok(None);
    };
    let Some(stsc) = find_box(&stbl_children, b"stsc") else {
        return Ok(None);
    };
    let Some(stsz) = find_box(&stbl_children, b"stsz") else {
        return Ok(None);
    };

    let stsd_rebuilt = match transform_stsd(data, stsd, is_video) {
        Ok(b) => b,
        Err(_) if !is_video => {
            // If an exotic QuickTime audio track can't be remuxed, drop audio rather than failing the video
            return Ok(None);
        }
        Err(e) => return Err(e),
    };

    let stsc_entries = parse_stsc(stsc.payload(data))?;
    let sample_sizes = parse_stsz(stsz.payload(data))?;
    let old_chunk_offsets = parse_chunk_offsets(&stbl_children, data)?;

    if old_chunk_offsets.is_empty() || sample_sizes.total_samples() == 0 {
        return Ok(None);
    }
    if stsc_entries.is_empty() {
        return Err("non-empty track has empty stsc".to_string());
    }

    // Copy each chunk belonging to this track contiguously into `mdat_payload`
    let mut new_rel_offsets = Vec::with_capacity(old_chunk_offsets.len());
    let mut run_idx = 0usize;
    let mut sample_cursor = 0usize;
    let total_samples = sample_sizes.total_samples();

    for (chunk_zero_idx, &old_off_u64) in old_chunk_offsets.iter().enumerate() {
        let chunk_one_idx = (chunk_zero_idx as u32) + 1;
        while run_idx + 1 < stsc_entries.len() && stsc_entries[run_idx + 1].first_chunk <= chunk_one_idx {
            run_idx += 1;
        }
        let samples_in_chunk = stsc_entries[run_idx].samples_per_chunk as usize;
        let mut chunk_len = 0usize;
        for _ in 0..samples_in_chunk {
            if sample_cursor >= total_samples {
                break;
            }
            let sz = sample_sizes
                .size_at(sample_cursor)
                .ok_or("sample index out of bounds")? as usize;
            chunk_len = chunk_len
                .checked_add(sz)
                .ok_or("chunk byte size overflow")?;
            sample_cursor += 1;
        }

        let old_off = usize::try_from(old_off_u64).map_err(|_| "chunk offset overflow")?;
        let old_end = old_off
            .checked_add(chunk_len)
            .ok_or("chunk range overflow")?;
        if old_end > data.len() {
            return Err(format!(
                "chunk {chunk_one_idx} range {old_off}..{old_end} exceeds input size {}",
                data.len()
            ));
        }

        let rel_off = mdat_payload.len() as u64;
        mdat_payload.extend_from_slice(&data[old_off..old_end]);
        new_rel_offsets.push(rel_off);
    }

    // Build placeholder stco or co64 box (fixed size!)
    let chunk_count = u32::try_from(new_rel_offsets.len()).map_err(|_| "too many chunks")?;
    let entry_width = if use_co64 { 8usize } else { 4usize };
    let mut chunk_table_payload = vec![0u8; 8 + new_rel_offsets.len() * entry_width];
    chunk_table_payload[4..8].copy_from_slice(&chunk_count.to_be_bytes());
    let chunk_table_box = build_box(if use_co64 { b"co64" } else { b"stco" }, &chunk_table_payload);

    // Assemble stbl
    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd_rebuilt);
    stbl_payload.extend_from_slice(stts.raw(data));
    if let Some(ctts) = find_box(&stbl_children, b"ctts") {
        stbl_payload.extend_from_slice(ctts.raw(data));
    }
    if let Some(stss) = find_box(&stbl_children, b"stss") {
        stbl_payload.extend_from_slice(stss.raw(data));
    }
    if let Some(sdtp) = find_box(&stbl_children, b"sdtp") {
        stbl_payload.extend_from_slice(sdtp.raw(data));
    }
    stbl_payload.extend_from_slice(stsc.raw(data));
    stbl_payload.extend_from_slice(stsz.raw(data));
    let chunk_table_in_stbl_payload = stbl_payload.len();
    stbl_payload.extend_from_slice(&chunk_table_box);
    let stbl_box = build_box(b"stbl", &stbl_payload);
    let stbl_header_len = stbl_box.len() - stbl_payload.len();

    // Assemble minf
    let mut minf_payload = Vec::new();
    if is_video {
        if let Some(vmhd) = find_box(&minf_children, b"vmhd") {
            minf_payload.extend_from_slice(vmhd.raw(data));
        } else {
            minf_payload.extend_from_slice(&build_box(b"vmhd", &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
        }
    } else if let Some(smhd) = find_box(&minf_children, b"smhd") {
        minf_payload.extend_from_slice(smhd.raw(data));
    } else {
        minf_payload.extend_from_slice(&build_box(b"smhd", &[0, 0, 0, 0, 0, 0, 0, 0]));
    }
    minf_payload.extend_from_slice(&build_canonical_dinf());
    let stbl_in_minf_payload = minf_payload.len();
    minf_payload.extend_from_slice(&stbl_box);
    let minf_box = build_box(b"minf", &minf_payload);
    let minf_header_len = minf_box.len() - minf_payload.len();

    // Assemble mdia
    let mut mdia_payload = Vec::new();
    mdia_payload.extend_from_slice(mdhd.raw(data));
    mdia_payload.extend_from_slice(&build_normalized_hdlr(&handler_type));
    let minf_in_mdia_payload = mdia_payload.len();
    mdia_payload.extend_from_slice(&minf_box);
    let mdia_box = build_box(b"mdia", &mdia_payload);
    let mdia_header_len = mdia_box.len() - mdia_payload.len();

    // Assemble trak
    let mut trak_payload = Vec::new();
    trak_payload.extend_from_slice(tkhd.raw(data));
    if let Some(edts) = find_box(&trak_children, b"edts") {
        trak_payload.extend_from_slice(edts.raw(data));
    }
    let mdia_in_trak_payload = trak_payload.len();
    trak_payload.extend_from_slice(&mdia_box);
    let trak_box = build_box(b"trak", &trak_payload);
    let trak_header_len = trak_box.len() - trak_payload.len();

    // Exact offset of the first entry inside stco/co64 (8-byte box hdr + 4-byte ver/flags + 4-byte count = 16)
    let chunk_table_box_hdr_len = chunk_table_box.len() - chunk_table_payload.len();
    let chunk_table_entries_offset = trak_header_len
        + mdia_in_trak_payload
        + mdia_header_len
        + minf_in_mdia_payload
        + minf_header_len
        + stbl_in_minf_payload
        + stbl_header_len
        + chunk_table_in_stbl_payload
        + chunk_table_box_hdr_len
        + 8;

    Ok(Some(PreparedTrack {
        is_video,
        trak_bytes: trak_box,
        chunk_table_entries_offset,
        chunk_rel_offsets: new_rel_offsets,
        use_co64,
    }))
}

/// Losslessly remuxes a QuickTime `.mov` or non-standard `.mp4` into a clean, faststart
/// ISO BMFF `.mp4` (`ftyp=mp42` + `moov` + `mdat`) without re-encoding video or audio frames.
pub fn remux_to_mp4(input: &[u8]) -> Result<RemuxOutcome, String> {
    if input.len() < 16 {
        return Err("input too small to be ISOBMFF/QuickTime".to_string());
    }
    let top_boxes = parse_boxes(input, 0, input.len())?;
    if is_clean_iso_mp4(input, &top_boxes) {
        return Ok(RemuxOutcome::Passthrough(input.to_vec()));
    }

    let moov = find_box(&top_boxes, b"moov").ok_or("missing moov box")?;
    let moov_children = parse_boxes(input, moov.payload_start, moov.end)?;
    let mvhd = find_box(&moov_children, b"mvhd").ok_or("missing mvhd box")?;

    // Live photos are 1–20 MB, well under 4 GiB, so stco (32-bit) almost always suffices.
    let use_co64 = input.len() > (u32::MAX as usize - 16 * 1024 * 1024);

    let mut mdat_payload = Vec::with_capacity(input.len());
    let mut tracks = Vec::new();
    for child in &moov_children {
        if &child.box_type != b"trak" {
            continue;
        }
        if let Some(prepared) = prepare_track(input, *child, &mut mdat_payload, use_co64)? {
            tracks.push(prepared);
        }
    }

    if !tracks.iter().any(|t| t.is_video) {
        return Err("no valid video track found in container".to_string());
    }

    let ftyp = build_ftyp_mp42();

    // Compute exact moov length (patching stco/co64 entries does NOT change any byte length)
    let mut moov_payload_len = mvhd.raw(input).len();
    for tr in &tracks {
        moov_payload_len += tr.trak_bytes.len();
    }
    let moov_header_len = if u32::try_from(8 + moov_payload_len).is_ok() {
        8usize
    } else {
        16usize
    };
    let moov_total_len = moov_header_len + moov_payload_len;
    let mdat_header_len = if u32::try_from(8 + mdat_payload.len()).is_ok() {
        8usize
    } else {
        16usize
    };
    let mdat_data_start = (ftyp.len() + moov_total_len + mdat_header_len) as u64;

    // Patch final absolute offsets into each track's stco/co64 table
    let mut moov_payload = Vec::with_capacity(moov_payload_len);
    moov_payload.extend_from_slice(mvhd.raw(input));
    for mut tr in tracks {
        let mut cursor = tr.chunk_table_entries_offset;
        for rel in &tr.chunk_rel_offsets {
            let abs = mdat_data_start
                .checked_add(*rel)
                .ok_or("absolute chunk offset overflow")?;
            if tr.use_co64 {
                tr.trak_bytes[cursor..cursor + 8].copy_from_slice(&abs.to_be_bytes());
                cursor += 8;
            } else {
                let abs32 = u32::try_from(abs)
                    .map_err(|_| "remuxed file exceeds 32-bit stco offset range")?;
                tr.trak_bytes[cursor..cursor + 4].copy_from_slice(&abs32.to_be_bytes());
                cursor += 4;
            }
        }
        moov_payload.extend_from_slice(&tr.trak_bytes);
    }

    let moov_box = build_box(b"moov", &moov_payload);
    debug_assert_eq!(moov_box.len(), moov_total_len);

    let mut out = Vec::with_capacity(ftyp.len() + moov_box.len() + mdat_header_len + mdat_payload.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov_box);
    write_box(&mut out, b"mdat", &mdat_payload);

    Ok(RemuxOutcome::Remuxed(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_full_box(fourcc: &[u8; 4], version: u8, flags: [u8; 3], body: &[u8]) -> Vec<u8> {
        let mut p = Vec::with_capacity(4 + body.len());
        p.push(version);
        p.extend_from_slice(&flags);
        p.extend_from_slice(body);
        build_box(fourcc, &p)
    }

    fn build_synthetic_apple_live_photo_mov(audio_version: u16) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        // Sample payloads: 2 video frames + 2 audio frames + 1 Apple mebx metadata blob
        let vid_frame_1 = b"HEVC_FRAME_ONE_12345".to_vec();
        let vid_frame_2 = b"HEVC_FRAME_TWO_67890ABCD".to_vec();
        let aud_frame_1 = b"AAC_PKT_1".to_vec();
        let aud_frame_2 = b"AAC_PKT_22".to_vec();
        let meta_blob = b"APPLE_GYRO_STILL_IMAGE_TIME_METADATA_PAYLOAD".to_vec();

        let mut ftyp_p = Vec::new();
        ftyp_p.extend_from_slice(b"qt  ");
        ftyp_p.extend_from_slice(&0x2005_0300u32.to_be_bytes());
        ftyp_p.extend_from_slice(b"qt  ");
        let ftyp = build_box(b"ftyp", &ftyp_p);

        // Place mdat BEFORE moov (non-faststart, standard iPhone MOV layout)
        let mut mdat_p = Vec::new();
        let mdat_data_start = (ftyp.len() + 8) as u32;
        let vid_off_1 = mdat_data_start + mdat_p.len() as u32;
        mdat_p.extend_from_slice(&vid_frame_1);
        let meta_off = mdat_data_start + mdat_p.len() as u32;
        mdat_p.extend_from_slice(&meta_blob);
        let aud_off_1 = mdat_data_start + mdat_p.len() as u32;
        mdat_p.extend_from_slice(&aud_frame_1);
        mdat_p.extend_from_slice(&aud_frame_2);
        let vid_off_2 = mdat_data_start + mdat_p.len() as u32;
        mdat_p.extend_from_slice(&vid_frame_2);
        let mdat = build_box(b"mdat", &mdat_p);

        // mvhd (version 0, 96 bytes body)
        let mvhd = build_full_box(b"mvhd", 0, [0, 0, 0], &[0u8; 96]);

        // Video track with hvc1 + hvcC + QuickTime colr(nclc) + Apple gama
        let hvcc = build_box(b"hvcC", &[1, 2, 3, 4, 5, 6]);
        let colr_nclc = build_box(b"colr", &[b'n', b'c', b'l', b'c', 0, 1, 0, 1, 0, 1]);
        let gama = build_box(b"gama", &[0, 2, 0x33, 0x33]);
        let mut hvc1_p = vec![0u8; 78];
        hvc1_p[7] = 1; // data_ref_idx
        hvc1_p.extend_from_slice(&hvcc);
        hvc1_p.extend_from_slice(&colr_nclc);
        hvc1_p.extend_from_slice(&gama);
        let hvc1 = build_box(b"hvc1", &hvc1_p);
        let mut vid_stsd_body = Vec::new();
        vid_stsd_body.extend_from_slice(&1u32.to_be_bytes());
        vid_stsd_body.extend_from_slice(&hvc1);
        let vid_stsd = build_full_box(b"stsd", 0, [0, 0, 0], &vid_stsd_body);

        let vid_stts = build_full_box(b"stts", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 20]);
        let mut vid_stsc_body = Vec::new();
        vid_stsc_body.extend_from_slice(&1u32.to_be_bytes());
        vid_stsc_body.extend_from_slice(&1u32.to_be_bytes()); // first_chunk = 1
        vid_stsc_body.extend_from_slice(&1u32.to_be_bytes()); // 1 sample per chunk
        vid_stsc_body.extend_from_slice(&1u32.to_be_bytes());
        let vid_stsc = build_full_box(b"stsc", 0, [0, 0, 0], &vid_stsc_body);
        let mut vid_stsz_body = Vec::new();
        vid_stsz_body.extend_from_slice(&0u32.to_be_bytes());
        vid_stsz_body.extend_from_slice(&2u32.to_be_bytes());
        vid_stsz_body.extend_from_slice(&(vid_frame_1.len() as u32).to_be_bytes());
        vid_stsz_body.extend_from_slice(&(vid_frame_2.len() as u32).to_be_bytes());
        let vid_stsz = build_full_box(b"stsz", 0, [0, 0, 0], &vid_stsz_body);
        let mut vid_stco_body = Vec::new();
        vid_stco_body.extend_from_slice(&2u32.to_be_bytes());
        vid_stco_body.extend_from_slice(&vid_off_1.to_be_bytes());
        vid_stco_body.extend_from_slice(&vid_off_2.to_be_bytes());
        let vid_stco = build_full_box(b"stco", 0, [0, 0, 0], &vid_stco_body);

        let mut vid_stbl_p = Vec::new();
        vid_stbl_p.extend_from_slice(&vid_stsd);
        vid_stbl_p.extend_from_slice(&vid_stts);
        vid_stbl_p.extend_from_slice(&vid_stsc);
        vid_stbl_p.extend_from_slice(&vid_stsz);
        vid_stbl_p.extend_from_slice(&vid_stco);
        let vid_stbl = build_box(b"stbl", &vid_stbl_p);

        // QuickTime alis dinf
        let alis_dinf = build_box(
            b"dinf",
            &build_full_box(b"dref", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 12, b'a', b'l', b'i', b's', 0, 0, 0, 1]),
        );
        let mut vid_minf_p = Vec::new();
        vid_minf_p.extend_from_slice(&build_full_box(b"vmhd", 0, [0, 0, 1], &[0u8; 8]));
        vid_minf_p.extend_from_slice(&alis_dinf);
        vid_minf_p.extend_from_slice(&vid_stbl);
        let vid_minf = build_box(b"minf", &vid_minf_p);

        let mut vid_hdlr_body = Vec::new();
        vid_hdlr_body.extend_from_slice(b"mhlr");
        vid_hdlr_body.extend_from_slice(b"vide");
        vid_hdlr_body.extend_from_slice(b"appl\0\0\0\0\0\0\0\0");
        vid_hdlr_body.extend_from_slice(b"\x10Core Media Video");
        let vid_hdlr = build_full_box(b"hdlr", 0, [0, 0, 0], &vid_hdlr_body);
        let mut vid_mdia_p = Vec::new();
        vid_mdia_p.extend_from_slice(&build_full_box(b"mdhd", 0, [0, 0, 0], &[0u8; 20]));
        vid_mdia_p.extend_from_slice(&vid_hdlr);
        vid_mdia_p.extend_from_slice(&vid_minf);
        let vid_mdia = build_box(b"mdia", &vid_mdia_p);

        // tkhd with 90-degree rotation matrix preserved
        let mut tkhd_body = vec![0u8; 80];
        tkhd_body[11] = 1; // track_id = 1
        tkhd_body[40] = 0x00;
        tkhd_body[41] = 0x01; // non-zero matrix marker
        let vid_tkhd = build_full_box(b"tkhd", 0, [0, 0, 3], &tkhd_body);
        let mut vid_trak_p = Vec::new();
        vid_trak_p.extend_from_slice(&vid_tkhd);
        vid_trak_p.extend_from_slice(&vid_mdia);
        let vid_trak = build_box(b"trak", &vid_trak_p);

        // Audio track: QuickTime SoundSampleEntry V1 or V2 with wave -> frma + esds
        let esds = build_full_box(b"esds", 0, [0, 0, 0], &[0x03, 0x19, 0x00, 0x01, 0x00]);
        let mut wave_p = Vec::new();
        wave_p.extend_from_slice(&build_box(b"frma", b"mp4a"));
        wave_p.extend_from_slice(&esds);
        let wave = build_box(b"wave", &wave_p);

        let mut mp4a_p = if audio_version == 1 {
            let mut v = vec![0u8; 44];
            v[7] = 1;
            v[8..10].copy_from_slice(&1u16.to_be_bytes()); // version = 1
            v[16..18].copy_from_slice(&2u16.to_be_bytes()); // 2 channels
            v[18..20].copy_from_slice(&16u16.to_be_bytes());
            v[24..28].copy_from_slice(&(44100u32 << 16).to_be_bytes());
            v
        } else {
            let mut v = vec![0u8; 64];
            v[7] = 1;
            v[8..10].copy_from_slice(&2u16.to_be_bytes()); // version = 2
            v[32..40].copy_from_slice(&48000.0f64.to_be_bytes());
            v[40..44].copy_from_slice(&2u32.to_be_bytes()); // 2 channels
            v
        };
        mp4a_p.extend_from_slice(&wave);
        let mp4a = build_box(b"mp4a", &mp4a_p);
        let mut aud_stsd_body = Vec::new();
        aud_stsd_body.extend_from_slice(&1u32.to_be_bytes());
        aud_stsd_body.extend_from_slice(&mp4a);
        let aud_stsd = build_full_box(b"stsd", 0, [0, 0, 0], &aud_stsd_body);

        let aud_stts = build_full_box(b"stts", 0, [0, 0, 0], &[0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 4, 0]);
        let mut aud_stsc_body = Vec::new();
        aud_stsc_body.extend_from_slice(&1u32.to_be_bytes());
        aud_stsc_body.extend_from_slice(&1u32.to_be_bytes());
        aud_stsc_body.extend_from_slice(&2u32.to_be_bytes()); // 2 samples in 1 chunk
        aud_stsc_body.extend_from_slice(&1u32.to_be_bytes());
        let aud_stsc = build_full_box(b"stsc", 0, [0, 0, 0], &aud_stsc_body);
        let mut aud_stsz_body = Vec::new();
        aud_stsz_body.extend_from_slice(&0u32.to_be_bytes());
        aud_stsz_body.extend_from_slice(&2u32.to_be_bytes());
        aud_stsz_body.extend_from_slice(&(aud_frame_1.len() as u32).to_be_bytes());
        aud_stsz_body.extend_from_slice(&(aud_frame_2.len() as u32).to_be_bytes());
        let aud_stsz = build_full_box(b"stsz", 0, [0, 0, 0], &aud_stsz_body);
        let mut aud_stco_body = Vec::new();
        aud_stco_body.extend_from_slice(&1u32.to_be_bytes());
        aud_stco_body.extend_from_slice(&aud_off_1.to_be_bytes());
        let aud_stco = build_full_box(b"stco", 0, [0, 0, 0], &aud_stco_body);

        let mut aud_stbl_p = Vec::new();
        aud_stbl_p.extend_from_slice(&aud_stsd);
        aud_stbl_p.extend_from_slice(&aud_stts);
        aud_stbl_p.extend_from_slice(&aud_stsc);
        aud_stbl_p.extend_from_slice(&aud_stsz);
        aud_stbl_p.extend_from_slice(&aud_stco);
        let aud_stbl = build_box(b"stbl", &aud_stbl_p);

        let mut aud_minf_p = Vec::new();
        aud_minf_p.extend_from_slice(&build_full_box(b"smhd", 0, [0, 0, 0], &[0u8; 4]));
        aud_minf_p.extend_from_slice(&alis_dinf);
        aud_minf_p.extend_from_slice(&aud_stbl);
        let aud_minf = build_box(b"minf", &aud_minf_p);

        let mut aud_hdlr_body = Vec::new();
        aud_hdlr_body.extend_from_slice(b"mhlr");
        aud_hdlr_body.extend_from_slice(b"soun");
        aud_hdlr_body.extend_from_slice(b"appl\0\0\0\0\0\0\0\0");
        aud_hdlr_body.extend_from_slice(b"Sound\0");
        let aud_hdlr = build_full_box(b"hdlr", 0, [0, 0, 0], &aud_hdlr_body);
        let mut aud_mdia_p = Vec::new();
        aud_mdia_p.extend_from_slice(&build_full_box(b"mdhd", 0, [0, 0, 0], &[0u8; 20]));
        aud_mdia_p.extend_from_slice(&aud_hdlr);
        aud_mdia_p.extend_from_slice(&aud_minf);
        let aud_mdia = build_box(b"mdia", &aud_mdia_p);

        let mut aud_trak_p = Vec::new();
        aud_trak_p.extend_from_slice(&build_full_box(b"tkhd", 0, [0, 0, 3], &[0u8; 80]));
        aud_trak_p.extend_from_slice(&aud_mdia);
        let aud_trak = build_box(b"trak", &aud_trak_p);

        // Apple metadata track (meta / mebx) that MUST be stripped
        let mut meta_hdlr_body = Vec::new();
        meta_hdlr_body.extend_from_slice(b"mhlr");
        meta_hdlr_body.extend_from_slice(b"meta");
        meta_hdlr_body.extend_from_slice(&[0u8; 12]);
        let meta_hdlr = build_full_box(b"hdlr", 0, [0, 0, 0], &meta_hdlr_body);
        let mut meta_stco_body = Vec::new();
        meta_stco_body.extend_from_slice(&1u32.to_be_bytes());
        meta_stco_body.extend_from_slice(&meta_off.to_be_bytes());
        let meta_mdia = build_box(
            b"mdia",
            &[
                build_full_box(b"mdhd", 0, [0, 0, 0], &[0u8; 20]),
                meta_hdlr,
                build_box(b"minf", &build_box(b"stbl", &build_full_box(b"stco", 0, [0, 0, 0], &meta_stco_body))),
            ]
            .concat(),
        );
        let meta_trak = build_box(
            b"trak",
            &[build_full_box(b"tkhd", 0, [0, 0, 3], &[0u8; 80]), meta_mdia].concat(),
        );

        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&vid_trak);
        moov_p.extend_from_slice(&aud_trak);
        moov_p.extend_from_slice(&meta_trak);
        let moov = build_box(b"moov", &moov_p);

        let mut mov = Vec::new();
        mov.extend_from_slice(&ftyp);
        mov.extend_from_slice(&mdat);
        mov.extend_from_slice(&moov);

        let mut expected_vid = vid_frame_1;
        expected_vid.extend_from_slice(&vid_frame_2);
        let mut expected_aud = aud_frame_1;
        expected_aud.extend_from_slice(&aud_frame_2);
        (mov, expected_vid, expected_aud)
    }

    #[test]
    fn test_remux_quicktime_mov_v1_and_v2_to_faststart_iso_mp4() {
        for ver in [1u16, 2u16] {
            let (mov, expected_vid, expected_aud) = build_synthetic_apple_live_photo_mov(ver);
            let outcome = remux_to_mp4(&mov).expect("remux should succeed");
            assert!(outcome.was_remuxed());
            let mp4 = outcome.into_bytes();

            let top = parse_boxes(&mp4, 0, mp4.len()).unwrap();
            assert_eq!(top.len(), 3);
            assert_eq!(&top[0].box_type, b"ftyp");
            assert_eq!(&top[0].payload(&mp4)[0..4], b"mp42");
            assert_eq!(&top[1].box_type, b"moov");
            assert_eq!(&top[2].box_type, b"mdat");

            // Metadata blob must have been stripped from mdat
            assert_eq!(top[2].payload(&mp4).len(), expected_vid.len() + expected_aud.len());

            // Verify only 2 tracks remain (vide + soun), and chunk offsets point to exact sample bytes
            let moov_c = parse_boxes(&mp4, top[1].payload_start, top[1].end).unwrap();
            let traks: Vec<BoxSpan> = moov_c.into_iter().filter(|b| &b.box_type == b"trak").collect();
            assert_eq!(traks.len(), 2);

            // Track 1: video chunks + colr normalized to nclx + gama stripped
            let v_tc = parse_boxes(&mp4, traks[0].payload_start, traks[0].end).unwrap();
            let v_mdia = find_box(&v_tc, b"mdia").unwrap();
            let v_mc = parse_boxes(&mp4, v_mdia.payload_start, v_mdia.end).unwrap();
            let v_minf = find_box(&v_mc, b"minf").unwrap();
            let v_minfc = parse_boxes(&mp4, v_minf.payload_start, v_minf.end).unwrap();
            let v_stbl = find_box(&v_minfc, b"stbl").unwrap();
            let v_stblc = parse_boxes(&mp4, v_stbl.payload_start, v_stbl.end).unwrap();

            let v_stsd = find_box(&v_stblc, b"stsd").unwrap();
            let v_entries = parse_boxes(&mp4, v_stsd.payload_start + 8, v_stsd.end).unwrap();
            let hvc1_children = parse_boxes(&mp4, v_entries[0].payload_start + 78, v_entries[0].end).unwrap();
            let colr = find_box(&hvc1_children, b"colr").unwrap();
            assert_eq!(&colr.payload(&mp4)[0..4], b"nclx");
            assert_eq!(colr.payload(&mp4).len(), 11);
            assert!(find_box(&hvc1_children, b"gama").is_none());

            let v_offsets = parse_chunk_offsets(&v_stblc, &mp4).unwrap();
            let v_sizes = parse_stsz(find_box(&v_stblc, b"stsz").unwrap().payload(&mp4)).unwrap();
            let mut recovered_vid = Vec::new();
            for (i, off) in v_offsets.iter().enumerate() {
                let sz = v_sizes.size_at(i).unwrap() as usize;
                let o = *off as usize;
                recovered_vid.extend_from_slice(&mp4[o..o + sz]);
            }
            assert_eq!(recovered_vid, expected_vid);

            // Track 2: audio converted to ISO V0 mp4a with direct esds + exact chunk bytes
            let a_tc = parse_boxes(&mp4, traks[1].payload_start, traks[1].end).unwrap();
            let a_mdia = find_box(&a_tc, b"mdia").unwrap();
            let a_mc = parse_boxes(&mp4, a_mdia.payload_start, a_mdia.end).unwrap();
            let a_minf = find_box(&a_mc, b"minf").unwrap();
            let a_minfc = parse_boxes(&mp4, a_minf.payload_start, a_minf.end).unwrap();
            let a_stbl = find_box(&a_minfc, b"stbl").unwrap();
            let a_stblc = parse_boxes(&mp4, a_stbl.payload_start, a_stbl.end).unwrap();

            let a_stsd = find_box(&a_stblc, b"stsd").unwrap();
            let a_entries = parse_boxes(&mp4, a_stsd.payload_start + 8, a_stsd.end).unwrap();
            assert_eq!(&a_entries[0].box_type, b"mp4a");
            assert_eq!(read_u16_be(a_entries[0].payload(&mp4), 8), Some(0)); // V0!
            let expected_sr = if ver == 1 { 44100u32 << 16 } else { 48000u32 << 16 };
            assert_eq!(read_u32_be(a_entries[0].payload(&mp4), 24), Some(expected_sr));
            let mp4a_children = parse_boxes(&mp4, a_entries[0].payload_start + 28, a_entries[0].end).unwrap();
            assert!(find_box(&mp4a_children, b"esds").is_some());

            let a_offsets = parse_chunk_offsets(&a_stblc, &mp4).unwrap();
            let a_off = a_offsets[0] as usize;
            assert_eq!(&mp4[a_off..a_off + expected_aud.len()], expected_aud.as_slice());

            // Second remux pass on already-clean MP4 MUST take Passthrough fast path!
            let second = remux_to_mp4(&mp4).expect("passthrough should succeed");
            assert!(!second.was_remuxed());
            assert_eq!(second.into_bytes(), mp4);
        }
    }
}
