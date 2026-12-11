# Android Native Client (`clients/android`, M2)

Native **Android 10+ (`minSdk 29`)** client for **immich-mesh-sync** built with **Kotlin 2.4 + AGP 9.5 + Jetpack Compose (Material 3) + MediaStore + ExifInterface + OkHttp 5**, implementing the full [`docs/protocol.md`](../../docs/protocol.md) `v1` coordinator sync protocol.

## Features

- **Material You 4-Tab Interface (`MainActivity.kt` & `PreviewGallery.kt`)**:
  - **同步 (Sync)**: Media & All Files Access permission checks, `dataSync` Foreground Service keep-alive (`SyncForegroundService.kt`) with throttled notification progress, real-time progress bar + throughput speed, Uploaded / Linked / Pulled / Archived counters, Pause / Resume / Safe Stop controls, Coordinator health check, Immich cloud bootstrap, one-tap **Sync Cloud Albums** (`reconcileSyncedAlbums`), and one-tap **Timestamp Repair** (`repairPulledTimestamps`).
  - **预览 (Visual Preview)**: 100% read-only dry-run scan → 2-column album cover cards for both cloud pull albums and local upload albums (with per-album checkboxes), **「本机已删 · 待留存」** preview, **「云端已删 · 待清理本机副本」** safe cross-device cleanup (`MediaStore.createDeleteRequest` native system confirmation), 3-column infinite-scrolling thumbnail grids with `实况` badges, and full-screen lightbox.
  - **日志 (Logs)**: Live timestamped sync console with copy & clear actions.
  - **设置 (Settings)**: Coordinator URL, `SYNC_TOKEN` (with one-tap clipboard pairing fill), device name, dual-lane upload / download / hash concurrency sliders, lossless EXIF patching toggle (`?patch_exif=true`), upload album sync toggle, and keep-screen-on toggle.
- **High-Throughput MediaStore & Metadata Engine (`GalleryRepository.kt` & `SyncRunner.kt`)**:
  - Paginated lightweight `MediaStore` scanner for 100k+ photo & video libraries with Gzip-compressed manifest submission.
  - Multi-threaded streaming `raw_sha1` + metadata-stripped JPEG/PNG `payload_sha1` deduplication (prevents re-uploading EXIF-stripped copies) and separate small-file / large-4K-video upload lanes.
  - Strict `(canonical_taken_at ASC, immich_asset_id ASC)` ordered pull pipeline with `Content-Length`, SHA-1, and JPEG/PNG framing verification, smart album routing (`DCIM/<Album>` vs `Pictures/<Album>`), and exact filesystem `mtime` + `DATE_TAKEN` preservation.
  - **Native Motion Photo 1.0 Synthesis**: Automatically pairs pulled Live Photos with coordinator-remuxed faststart MP4 streams, injects `GCamera:MotionPhoto="1"` + `Container:Directory` XMP `APP1` metadata, and saves as `*_MP.jpg` for native playback in Google Photos & Android system galleries.
  - **Apple Special HEIC Rescue**: 64×64 native decode probe preserves normal camera SDR/HDR HEIC originals untouched while seamlessly rescuing undecodable 10-bit PQ / 4:4:4 iOS HEICs via full-resolution server Q95 JPG transcoding (`?heic_compat=jpg`, falling back to Immich `preview`) with exact EXIF & timezone preservation.

## Build & Installation

### Option A — Prebuilt Signed Release APK (Recommended)
Download `immich-mesh-sync-android-release.apk` directly from [GitHub Releases](https://github.com/yingchao6622/immich-mesh-sync/releases) (automatically built and signed by [`.github/workflows/android-build.yml`](../../.github/workflows/android-build.yml) for seamless in-place upgrades).

### Option B — Build Locally via CLI or Android Studio
Requires **JDK 21** and Android SDK (`compileSdk 37.2`, `targetSdk 36`):

```bash
cd clients/android
./gradlew assembleDebug
# Output: app/build/outputs/apk/debug/app-debug.apk
```

Or open `clients/android` directly in **Android Studio**, connect your Android phone over USB, and click **Run**.
