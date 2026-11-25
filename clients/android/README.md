# Android Native Thin Shell (`clients/android`)

Minimal foreground-only native Android client for **immich-mesh-sync** built with **Kotlin + Jetpack Compose + MediaStore + OkHttp**.

## Features Implemented

- **Lightweight MediaStore Scanner (`GalleryRepository.kt`)**: Paginated projection of only `_ID`, `SIZE`, `DATE_MODIFIED`, `DATE_TAKEN`, `DISPLAY_NAME`, `MIME_TYPE` across `Images` & `Video` — handles ~100k assets with minimal memory.
- **Streaming SHA-1 & Two-Lane Upload (`SyncRunner.kt`)**: Fixed 256 KB buffer streaming SHA-1 via `ContentResolver.openInputStream`; small files (`< 50 MB`, 4 workers) and large videos (`>= 50 MB`, 1 worker) run on separate lanes.
- **Gzip Manifest + Deletion Circuit Breaker**: Compresses 100k-item manifest with Gzip (~2 MB), prompts user via confirmation dialog whenever `requires_delete_confirm == true` before archiving to Immich retention album.
- **Ascending Full Pull + EXIF Patch Toggle**: Downloads missing assets concurrently into app cache, then writes strictly in `canonical_taken_at ASC` order into `MediaStore` (`DATE_TAKEN` + `DATE_MODIFIED`), with an optional `patch_exif` switch for non-EXIF screenshots/WeChat images and double-hash `ack-pulled` reporting.
- **Foreground Keep-Screen-On**: Keeps screen awake during active sync via `FLAG_KEEP_SCREEN_ON`.

## Build & Run

### Option 1: GitHub Actions Auto-Build
Every push to `main` touching `clients/android/**` (or manual trigger via **Actions → Android APK Build → Run workflow**) builds `immich-mesh-sync-android-debug.apk` and `immich-mesh-sync-android-release-unsigned.apk` as downloadable artifacts (and attaches them to published GitHub Releases).

### Option 2: Local CLI or Android Studio
1. CLI build: run `./gradlew assembleDebug` in `clients/android` (APK outputs to `app/build/outputs/apk/debug/app-debug.apk`).
2. Or open `clients/android` in **Android Studio** (Mac or Windows) and connect your Android device over USB (no paid signing account needed).
3. Launch the app, configure `Coordinator URL` (e.g. `http://192.168.x.x:8090`), `SYNC_TOKEN`, and `Device Name`, grant Photos & Videos permission, and tap **一键同步**.
