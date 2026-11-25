# immich-mesh-sync

Cross-platform (**Android / iOS / HarmonyOS 7**) full-mirror photo & video sync system for ~100k+ assets, built on top of an existing **Immich** server.

## Architecture

- **Immich (existing)**: Source of truth for original media storage, SHA-1 deduplication, thumbnails, transcoding, search, and Web UI review.
- **Coordinator (`server/`, Rust + Axum + SQLite WAL)**: Lightweight server-side brain running alongside Immich.
  - Maintains global asset state (`Active`, `ArchivedRetention`, `DeletedPermanent`) and per-device mappings (`(device_id, local_id) <-> immich_asset_id`).
  - Performs 100k-item manifest diffs in milliseconds, enforces deletion circuit-breaker protection, proxies streaming uploads/downloads, normalizes canonical capture timestamps (including 8h video TZ shift detection & optional lossless JPEG EXIF injection), and drives strictly ordered ascending full pulls (`canonical_taken_at ASC, immich_asset_id ASC`).
- **Native Thin Shells (`clients/`)**: Foreground manual-trigger native apps with zero complex local state:
  - `clients/android` (M2): Kotlin + Jetpack Compose + `MediaStore`
  - `clients/ios` (M3): Swift + SwiftUI + `PhotoKit`
  - `clients/harmonyos` (M3): ArkTS + ArkUI + `PhotoAccessHelper` (HarmonyOS 7)

## Quick Start (Coordinator Server)

### 1. Configure environment

Copy or export environment variables:

```bash
export SYNC_TOKEN="replace-with-strong-secret"
export IMMICH_BASE_URL="http://127.0.0.1:2283"
export IMMICH_API_KEY="your-immich-api-key"
export RETENTION_ALBUM_NAME="本地已删-待复核"
export DATA_DIR="./data"
export BIND_ADDR="0.0.0.0:8090"
```

### 2. Run locally with Cargo

```bash
cd server
cargo run --release
```

### 3. Run with Docker Compose (alongside Immich)

```bash
docker compose up -d --build
```

### 4. Bootstrap existing Immich library

```bash
curl -X POST http://127.0.0.1:8090/api/v1/admin/bootstrap-immich \
  -H "Authorization: Bearer $SYNC_TOKEN"
```

## Documentation

- [Sync Protocol Specification](docs/protocol.md)
- [EXIF & Timestamp Normalization Strategy](docs/exif-strategy.md)
