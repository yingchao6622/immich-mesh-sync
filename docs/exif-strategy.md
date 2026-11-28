# EXIF, Timezone & Deduplication Strategy

## 1. Single Source of Truth (`canonical_taken_at` & `explicit_tz_offset_seconds`)

Every asset stored in the Coordinator resolves normalized capture metadata `(canonical_taken_at, tz_offset_seconds, explicit_tz_offset_seconds, exif_status)`:

1. **Image EXIF** (`DateTimeOriginal` + `OffsetTimeOriginal` / `OffsetTimeDigitized` / `OffsetTime` via `kamadak-exif`):
   - Validated against plausible range (`1990-01-01` .. `now + 48h`).
   - Explicit timezone semantics (`Option<i32>`):
     - `Some(offset_sec)` when an explicit EXIF/ISO timezone tag is present — including `Some(0)` for genuine `UTC+00:00` (`Z` / `+00:00`) travel photos.
     - `None` when no timezone offset tag was embedded in the file (falls back to `DEFAULT_TZ_OFFSET_SECONDS`, e.g. `28800` for `UTC+08:00`, or the client's local timezone).
   - Marks `exif_status = OK`.
2. **Filename timestamp extraction** (when EXIF is absent — e.g. screenshots, WeChat/QQ exports):
   - Matches `YYYYMMDD_HHMMSS` / `YYYY-MM-DD-HH-MM-SS` / Unix ms (`wx_camera_1732360000000`, `mmexport1732360000000`).
   - Marks `exif_status = MISSING_EXIF`.
3. **Video 8-hour UTC shift detection**:
   - Compares container/Immich timestamp against source device `taken_at` / `modified_at`.
   - If `abs(video_ts - device_ts)` is within `28800 ± 300` seconds (8 hours ± 5 min), calibrates to the true local-adjusted UTC epoch and marks `exif_status = VIDEO_TZ_SHIFTED`.
4. **Fallback**:
   - Uses source device gallery `taken_at` (or `modified_at`), marking `exif_status = MISSING_EXIF` for images.

## 2. Magic-Byte Sniffing & Layered Write-Back Strategy

- **Camera originals with valid EXIF (`OK`)**: Zero byte modification across all platforms; written via native gallery APIs in strict ascending `(canonical_taken_at ASC, immich_asset_id ASC)` order.
- **iOS (`PhotoKit`)**: Zero byte modification on pull (`PHAssetCreationRequest.creationDate = Date(timeIntervalSince1970: canonicalTakenAt)`), plus lossless `CGImageDestinationCopyImageSource` EXIF patching when enabled.
- **Android (`MediaStore`) & HarmonyOS 5/6/7 (`PhotoAccessHelper`)**:
  - Native API `DATE_TAKEN` + `DATE_MODIFIED` + exact filesystem `mtime` (when Android All Files Access is granted).
  - **Magic-byte lossless EXIF injection (`?patch_exif=true`)**: Sniffs actual file header bytes (handling disguised extensions like JPEG saved as `.png`) and losslessly injects:
    - **JPEG**: Standard `APP1` EXIF segment (`DateTimeOriginal`, `DateTimeDigitized`, `OffsetTimeOriginal`) right after SOI (`FF D8`) without re-encoding scan data.
    - **PNG**: Standard `eXIf` chunk (with valid IEEE CRC-32) right after `IHDR` without touching `IDAT` compressed pixel data.

## 3. Dual-Layer Anti-Loop Hash Aliases (`hash_aliases`)

1. **`EXIF_PATCHED` / `MOTION_PHOTO` / `HEIC_COMPAT` post-pull aliases**: Clients submit the final written `local_sha1` in `/api/v1/sync/ack-pulled`, which the Coordinator records in `hash_aliases` so patched JPEGs/PNGs, synthesized `*_MP.jpg` Motion Photos, or rescued HEIC→JPGs are never re-uploaded as new photos.
2. **`IMAGE_PAYLOAD` metadata-stripped deduplication (`payload_sha1`)**: Both the Coordinator background indexer and Android/HarmonyOS clients compute a deterministic SHA-1 over pure image scan/chunk payloads (skipping JPEG `APP0–APP15`/`COM` and PNG `eXIf`/`tEXt`/`iTXt`/`zTXt`/`tIME`/`pHYs`), automatically linking legacy EXIF-stripped phone copies to EXIF-intact cloud originals without duplicate uploads.
