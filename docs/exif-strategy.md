# EXIF & Timestamp Normalization Strategy

## 1. Single Source of Truth (`canonical_taken_at`)

Every asset stored in the Coordinator gets a normalized `(canonical_taken_at, tz_offset_seconds, exif_status)`:

1. **Image EXIF** (`DateTimeOriginal` + `OffsetTimeOriginal` via `kamadak-exif`):
   - Validated against plausible range (`1990-01-01` .. `now + 48h`).
   - If present and valid → `exif_status = OK`.
2. **Filename timestamp extraction** (when EXIF is absent — e.g. screenshots, WeChat exports):
   - Matches `YYYYMMDD_HHMMSS` / `YYYY-MM-DD-HH-MM-SS` / Unix ms (`wx_camera_1732360000000`, `mmexport1732360000000`).
   - Marks `exif_status = MISSING_EXIF`.
3. **Video 8-hour UTC shift detection**:
   - Compares container/Immich timestamp against source device `taken_at` / `modified_at`.
   - If `abs(video_ts - device_ts)` is within `28800 ± 300` seconds (8 hours ± 5 min), calibrates to the true local-adjusted UTC epoch and marks `exif_status = VIDEO_TZ_SHIFTED`.
4. **Fallback**:
   - Uses source device gallery `taken_at` (or `modified_at`), marking `exif_status = MISSING_EXIF` for images.

## 2. Layered Write-Back Strategy by Platform

- **Camera originals with valid EXIF (`OK`)**: Zero byte modification across all 3 platforms; write via native gallery APIs + ascending serial order.
- **iOS (`PhotoKit`)**: Always zero byte modification; `PHAssetCreationRequest.creationDate = Date(timeIntervalSince1970: canonicalTakenAt)` handles screenshots, PNGs, HEICs, and videos accurately.
- **Android (`MediaStore`) & HarmonyOS 7 (`PhotoAccessHelper`)**:
  - Default: native API `DATE_TAKEN` + `DATE_MODIFIED` + file `mtime`.
  - On-demand (`?patch_exif=true`): for `MISSING_EXIF` JPEGs, coordinator losslessly inserts a standard APP1/EXIF segment (`DateTimeOriginal`, `DateTimeDigitized`, `OffsetTimeOriginal`) directly after JPEG SOI (`FF D8`) without touching image scan data.
  - Anti-loop guarantee: phone submits the post-write `local_sha1` in `/api/v1/sync/ack-pulled`, which the coordinator stores in `hash_aliases(kind = 'EXIF_PATCHED')` so modified hashes are never treated as new photos.
