# immich-mesh-sync

[![Release](https://img.shields.io/github/v/release/yingchao6622/immich-mesh-sync?color=2563eb)](https://github.com/yingchao6622/immich-mesh-sync/releases)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Server Rust CI](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/server-test.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/server-test.yml)
[![Docker Multi-Arch](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/docker-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/docker-build.yml)
[![Android APK](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/android-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/android-build.yml)
[![HarmonyOS HAP](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/harmonyos-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/harmonyos-build.yml)
[![iOS IPA](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/ios-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/ios-build.yml)

**[中文](README.md) | English | [Changelog (中文)](CHANGELOG.md) | [Roadmap](ROADMAP.md)**

Cross-platform (**Android / HarmonyOS 5·6·7 / iOS**) full-mirror photo & video sync system designed for **100k+ media assets**, built on top of an existing **Immich** server.

## Upgrade notes

- Set a distinct `ADMIN_TOKEN` for the dashboard. If blank, `SYNC_TOKEN` retains admin access. After separation, phones use only `SYNC_TOKEN`. Bootstrap the library from the dashboard.
- Back up the coordinator and Immich media separately. Upgrade the server and clients and refresh previews. Older clients can still transfer media. They cannot propagate deletions without reporting a complete scan.
- Filtered batches support S (identical originals) and explicitly previewed A (verified padding-only differences). B and C require individual review. X blocks cleanup. Every T1 execution rechecks original bytes. The formal audit samples across file sizes, formats and time differences. Set `DEDUP_AUDIT_MAX_MIB` to 1–512 MiB per file (default 128). Files over 8 MiB use temporary disk space. Previously oversized groups can be retried separately after increasing the limit. Album migration failure blocks cleanup of that group. Recovery depends on Immich trash settings.
- [Verification scope and remaining work](docs/implementation-status.md) · [Protocol](docs/protocol.md)

## Table of Contents

- [Key Features](#key-features)
- [Component Status](#component-status)
- [Repository Layout](#repository-layout)
- [Quick Start](#quick-start)
  - [1. Configure environment variables](#1-configure-environment-variables)
  - [2. Run with Docker Compose (recommended, amd64 & arm64)](#2-run-with-docker-compose-recommended-amd64--arm64)
  - [3. Run locally with Cargo](#3-run-locally-with-cargo)
  - [4. Web Admin Dashboard & bootstrapping existing Immich library](#4-web-admin-dashboard--bootstrapping-existing-immich-library)
  - [5. Run the Android client](#5-run-the-android-client)
  - [6. Run the HarmonyOS 5/6/7 client](#6-run-the-harmonyos-567-client)
- [Environment Variables](#environment-variables)
- [Testing & Verification](#testing--verification)
- [Roadmap & Documentation](#roadmap--documentation)

---

## Key Features

- **Immich as the Single Source of Truth**: Reuses your existing Immich deployment for original media storage, SHA-1 deduplication, thumbnails, transcoding, search, and Web UI review.
- **Lightweight Coordinator (`server/`, Rust + Axum + SQLite WAL)**: Companion server-side brain running alongside Immich:
  - Tracks global asset lifecycle (`ACTIVE`, `ARCHIVED_RETENTION`, `TRASHED`, `DELETED_PERMANENT`) and per-device mappings (`(device_id, local_id) <-> immich_asset_id`).
  - Supports Gzip-compressed manifests up to 64 MB and completes **100k-asset manifest diffs in under 1 second**.
  - **Non-Destructive Retention + Deletion Circuit Breaker**: Local deletions on a phone never hard-delete originals; assets are archived into a dedicated Immich retention album (default `本地已删-待复核`). Exceeding the safety threshold (`> 50` items or `> 5%`, or an empty manifest) forces explicit user confirmation. Unarchiving in Immich Web UI automatically restores assets back to `ACTIVE`.
  - **Immich Version Auto-Adaptation**: Automatically detects server version — fully tested against Immich v1 / v2 / v3.4+.
  - **Canonical Capture Time & Magic-Byte Lossless EXIF Injection**: Resolves `canonical_taken_at` from valid EXIF, filename timestamps, and 8-hour video UTC-shift calibration; sniffs real file magic bytes to inject lossless JPEG `APP1` / PNG `eXIf` headers (`?patch_exif=true`) while preserving explicit timezone offsets (`Option<i32>`), paired with `hash_aliases` double-hash & metadata-stripped `payload_sha1` tracking to prevent re-upload loops.
  - **Strictly Ordered Ascending Pulls**: Pulls missing `ACTIVE` assets ordered by `(canonical_taken_at ASC, immich_asset_id ASC)` for consistent gallery timelines across devices, automatically catching older backdated uploads and restored assets.
  - **End-to-End Live / Motion / Moving Photo Interop (Pure-Rust ISOBMFF Remuxer)**: Filters companion `.mov`/`.mp4` streams out of standalone pulls, losslessly remuxes Apple QuickTime `.mov` into faststart ISO `mp42` `.mp4` in zero-dependency pure Rust (zero Docker image size bloat), and synthesizes native **HarmonyOS Moving Photos (`PhotoSubtype.MOVING_PHOTO`, bidirectional upload + pull)** and **Android Motion Photos 1.0 (`*_MP.jpg` XMP `Container:Directory`)**.
  - **Constant-Memory Streaming**: Streams uploads and downloads end-to-end to handle multi-GB 4K videos safely.
- **Native Clients (`clients/`)**: Android (Jetpack Compose + AGP 9 / compileSdk 37.2) and Pure HarmonyOS 5/6/7 (ArkTS + ArkUI + `rcp` Keep-Alive + `TaskPool` + `dataTransfer` background keep-alive) ship with 4-tab visual previews, per-album upload/pull toggles, one-tap cloud album reconciliation, and real-device verification.

---

## Component Status

| Component | Path | Tech Stack | Status |
| --- | --- | --- | --- |
| Coordinator Server (M1) | [`server/`](server/) | Rust 2024 + Axum + SQLite WAL + Debian Trixie (`libheif`) | ✅ Implemented & verified on x86_64 and ARM64 (GHCR multi-arch) |
| Android Client (M2) | [`clients/android/`](clients/android/) | Kotlin 2.4 + AGP 9.5 + Jetpack Compose + `MediaStore` + OkHttp 5 | ✅ Implemented & verified on device (signed Release APK CI) |
| HarmonyOS 5/6/7 Client (M3a) | [`clients/harmonyos/`](clients/harmonyos/) | ArkTS + ArkUI + `PhotoAccessHelper` + `rcp` + `TaskPool` + `BackgroundTasksKit` | ✅ Implemented & verified on device (unsigned Release HAP CI) |
| iOS Client (M3b) | [`clients/ios/`](clients/ios/) | Swift + SwiftUI + `PhotoKit` + `ImageIO` | 🧪 Full sync flow & GitHub Actions IPA build implemented (ready for device testing) |

---

## Repository Layout

```text
immich-mesh-sync/
├── README.md                 # 中文文档
├── README.en.md              # English Documentation (this file)
├── ROADMAP.md                # Project Roadmap / 项目路线图
├── .env.example              # Environment variable template
├── docker-compose.yml        # Docker Compose deployment
├── docs/
│   ├── protocol.md           # Sync protocol v1 specification
│   └── exif-strategy.md      # EXIF & timestamp normalization strategy
├── server/                   # Rust Coordinator server
│   ├── Cargo.toml
│   ├── Dockerfile
│   ├── src/
│   │   ├── api/              # HTTP routes, Bearer auth, Gzip decompression, streaming & live-video endpoints
│   │   ├── exifnorm/         # EXIF parsing, filename timestamps, 8h video fix, lossless JPEG/PNG EXIF patch
│   │   ├── immich/           # Immich REST client with v1/v2/v3 version adaptation
│   │   ├── isobmff/          # Zero-dep pure-Rust QuickTime .mov → faststart ISO .mp4 remuxer
│   │   ├── store/            # SQLite WAL persistence & schema.sql
│   │   └── syncengine/       # 100k diff, circuit breaker, hash dedup, pull & retention reconciliation
│   └── tests/                # Mock-Immich E2E integration & 100k performance tests
└── clients/
    ├── android/              # Android native client (M2)
    ├── harmonyos/            # Pure HarmonyOS 5/6/7 native client (M3a)
    └── ios/                  # iOS native client (M3b)
```

---

## Quick Start

### 1. Configure environment variables

```bash
cp .env.example .env
# Edit .env and set at least SYNC_TOKEN, IMMICH_BASE_URL, and IMMICH_API_KEY
```

### 2. Run with Docker Compose (recommended, amd64 & arm64)

- **Option A (Recommended, zero local compilation)**: GitHub Actions ([`.github/workflows/docker-build.yml`](.github/workflows/docker-build.yml)) automatically builds and pushes multi-arch (`linux/amd64` + `linux/arm64`) images to `ghcr.io/yingchao6622/immich-mesh-sync:latest`:
  ```bash
  docker compose pull && docker compose up -d
  ```
- **Option B (Build locally from source)**:
  ```bash
  docker compose up -d --build
  ```

**Testing a PR image** — Opening, reopening or updating a same-repository PR publishes a multi-architecture image tagged `pr-<number>`. Fork and Dependabot PRs run build checks only. For PR #1, add this line to your test deployment’s `.env` and run the commands in Option A.

```dotenv
COORDINATOR_IMAGE=ghcr.io/yingchao6622/immich-mesh-sync:pr-1
```

Remove this override and repeat Option A to return to `latest`. Back up your data before testing. Changing images does not roll back database changes.

> **Linux / Rockchip ARM tips**:
> - When Immich runs on the same Linux/ARM host (e.g., RK3588 / RK3568), set `IMMICH_BASE_URL` to `http://host.docker.internal:2283` or your host LAN IP instead of `127.0.0.1`.
> - When building locally (Option B) on 2–4 GB RAM ARM boards, set `CARGO_BUILD_JOBS=2` in `.env` to avoid OOM during compilation.

### 3. Run locally with Cargo

Requires latest stable Rust (`edition = "2024"`, recommended Rust `1.89+`):

```bash
export SYNC_TOKEN="replace-with-strong-secret"
export ADMIN_TOKEN="replace-with-different-strong-secret"
export IMMICH_BASE_URL="http://127.0.0.1:2283"
export IMMICH_API_KEY="your-immich-api-key"

cd server
cargo run --release
```

### 4. Web Admin Dashboard & bootstrapping existing Immich library

Open **`http://<HOST_IP>:8090/`** in your browser and sign in with `ADMIN_TOKEN` (or `SYNC_TOKEN` if unset) to access the embedded **Web Admin Dashboard** (zero extra containers):
- Inspect Immich connectivity/version, active/retention/pruned asset counters, metadata-stripped image payload dedup index coverage, and connected devices;
- One-click **Bootstrap Immich** (automatically prunes merged/deleted ghost records) and **Build Image Payload Dedup Index** (`payload_sha1`) with live progress bar;
  - The indexer lets you pick **1 worker (low-load, default, NAS-friendly) / 2 (balanced) / 4 (fast)** and can be **stopped** anytime: in-flight files finish, written index entries are kept, and the next run resumes incrementally;
- Review the retention album (`本地已删-待复核`) with thumbnails and high-res lightbox, and restore selected assets back to `ACTIVE` in one click.

Or via CLI:

```bash
# Verify coordinator health, Immich connectivity, detected version, and retention album
curl http://127.0.0.1:8090/api/v1/health \
  -H "Authorization: Bearer $SYNC_TOKEN"

# Import existing Immich library (timeline + archive) and prune vanished ghost assets
curl -X POST http://127.0.0.1:8090/api/v1/admin/bootstrap-immich \
  -H "Authorization: Bearer ${ADMIN_TOKEN:-$SYNC_TOKEN}"
```

> **Deduplication guide for existing phones** (if you previously used Immich's official mobile backup across devices or have EXIF-stripped copies on an older Android phone):
> 1. Turn off auto-backup in the official Immich mobile apps;
> 2. Run **Administration → Jobs → Duplicate Detection** in Immich Web and merge existing duplicates under **Utilities → Duplicates** (keeping the EXIF-intact originals);
> 3. Open the Coordinator Web Dashboard (`http://<HOST_IP>:8090/`), click **Bootstrap Immich** (prunes merged ghost IDs), then click **Build Image Payload Dedup Index**;
> 4. Scan & preview on Android / HarmonyOS (you can now toggle individual local upload albums too): EXIF-stripped copies automatically link via `payload_sha1` without re-uploading.

### 5. Run the Android client

- **Option A (Recommended, signed Release APK)**: Download `immich-mesh-sync-android-release.apk` from the **Releases** page (built & signed automatically by [`.github/workflows/android-build.yml`](.github/workflows/android-build.yml) for seamless in-place upgrades).
- **Option B (Local build)**: Open [`clients/android`](clients/android/) in **Android Studio** and run over USB, or run `./gradlew assembleDebug` in `clients/android`.
- Launch the app, enter `Coordinator URL` (e.g. `http://192.168.x.x:8090`), `SYNC_TOKEN`, and `Device Name`, grant gallery & All Files Access permissions, and tap **Preview** or **Sync**.

### 6. Run the HarmonyOS 5/6/7 client

- **Option A (Unsigned Release HAP + local self-signing)**: Because Huawei AGC provisioning profiles embed developer identity and device UDIDs, public **Releases** publish `immich-mesh-sync-harmonyos-unsigned.hap` (built by [`.github/workflows/harmonyos-build.yml`](.github/workflows/harmonyos-build.yml) using Huawei's official Command Line Tools). Sign it locally with your own AGC `.p12`/`.cer`/`.p7b` and install via `hdc` following [`clients/harmonyos/README.md`](clients/harmonyos/README.md).
- **Option B (DevEco Studio)**: Open [`clients/harmonyos`](clients/harmonyos/) in DevEco Studio, configure your own `bundleName` & AGC signing profile (with `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` ACL permissions), and run directly on your device.

---

## Environment Variables

| Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `SYNC_TOKEN` | Yes | — | Mobile sync token |
| `ADMIN_TOKEN` | No | Falls back to `SYNC_TOKEN` | Separate token for administration. Must differ from the sync token when set. |
| `IMMICH_BASE_URL` | Yes | — | Base URL of your Immich server (`http://host.docker.internal:2283` on same Docker host) |
| `IMMICH_API_KEY` | Yes | — | Immich API key with asset, album, and timeline permissions |
| `BIND_ADDR` | No | `0.0.0.0:8090` | Listen address for the coordinator server |
| `COORDINATOR_PORT` | No | `8090` | Host port mapping in `docker-compose.yml` |
| `DATA_DIR` | No | `./data` | Directory for SQLite database (`coordinator.db`) and temp files |
| `RETENTION_ALBUM_NAME` | No | `本地已删-待复核` | Immich album name used to hold locally deleted assets |
| `RETENTION_ALBUM_ID` | No | empty | Optional pre-existing Immich retention album UUID |
| `DELETE_CIRCUIT_BREAKER_ABS` | No | `50` | Max unconfirmed local deletions before tripping circuit breaker |
| `DELETE_CIRCUIT_BREAKER_RATIO` | No | `0.05` | Max unconfirmed deletion ratio (`0.05` = 5%) |
| `DEFAULT_TZ_OFFSET_SECONDS` | No | `28800` | Default timezone offset in seconds (`28800` = `UTC+08:00`) |
| `AUTO_BOOTSTRAP_INTERVAL_MINS` | No | `0` | Periodic background Immich auto-bootstrap interval in minutes (`0` = disabled; live-editable in Web Dashboard) |
| `CARGO_BUILD_JOBS` | No | auto | Optional Cargo build job limit for Docker builds (set `2` on low-RAM ARM boards) |
| `RUST_LOG` | No | `coordinator=info,tower_http=info` | Tracing log filter |

---

## Testing & Verification

```bash
cd server
cargo test -- --nocapture
cargo clippy --all-targets
```

---

## Roadmap & Documentation

- [Project Roadmap (`ROADMAP.md`)](ROADMAP.md)
- [中文文档 (`README.md`)](README.md)
- [Sync Protocol Specification (`docs/protocol.md`)](docs/protocol.md)
- [EXIF & Timestamp Normalization Strategy (`docs/exif-strategy.md`)](docs/exif-strategy.md)
- [Android Client Guide (`clients/android/README.md`)](clients/android/README.md)
- [HarmonyOS 5/6/7 Client Guide (`clients/harmonyos/README.md`)](clients/harmonyos/README.md)
- [iOS Client Guide (`clients/ios/README.md`)](clients/ios/README.md)
- [Contributing Guide (`CONTRIBUTING.md`)](CONTRIBUTING.md)
- [Security Policy (`SECURITY.md`)](SECURITY.md)

---

## License

Consistent with upstream Immich, this project is licensed under the [**GNU Affero General Public License v3.0 (AGPL-3.0)**](LICENSE).
