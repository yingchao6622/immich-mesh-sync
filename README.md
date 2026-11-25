# immich-mesh-sync

**[中文](#中文) | [English](#english)**

---

<a id="中文"></a>

## 中文

基于已有 **Immich** 服务端构建的跨平台（**Android / iOS / HarmonyOS 7**）全量镜像相册同步系统，面向 **10 万+ 照片与视频资产**设计。

### 核心特性

- **以 Immich 为唯一事实源**：复用现有 Immich 负责原图存储、SHA-1 去重、缩略图、转码、搜索与 Web 端管理。
- **轻量协调服务（`server/`，Rust + Axum + SQLite WAL）**：与 Immich 并行部署的服务端大脑：
  - 维护全局资产状态（`ACTIVE`、`ARCHIVED_RETENTION`、`DELETED_PERMANENT`）与逐设备本地映射（`(device_id, local_id) <-> immich_asset_id`）。
  - 支持 Gzip 压缩清单，**10 万级清单 Diff 亚秒级完成**。
  - **非破坏性删除留存 + 删除熔断**：手机本地删图不会物理删除原图，而是归档到 Immich 留存相册（如 `本地已删-待复核`）；单次删除超过绝对值或比例阈值（默认 `> 50` 张或 `> 5%`）或空清单时强制触发熔断确认；在 Immich Web 取消归档后自动恢复为 `ACTIVE`。
  - **兼容新旧版 Immich API**：自动探测服务器版本，v1.132+ / v2+ 使用 `visibility: "archive"`，旧版自动回退 `isArchived: true`。
  - **规范拍摄时间与 EXIF 策略**：统一解析 `canonical_taken_at`（支持 EXIF、文件名时间、视频 8 小时时区偏移校准），按需为无 EXIF 的 JPEG 无损注入 APP1/EXIF 头（`?patch_exif=true`），并通过 `hash_aliases` 双哈希机制防止二次回传死循环。
  - **严格升序全量拉取**：按 `(canonical_taken_at ASC, immich_asset_id ASC)` 顺序落盘，保持各端相册时间线一致，且自动补拉晚上传的历史旧照与从留存区恢复的照片。
  - **恒定内存流式传输**：服务端上传与下载均采用流式读写，支持数 GB 4K 视频。
- **原生薄壳客户端（`clients/`）**：前台手动触发、零复杂本地状态机。

### 当前模块状态

| 模块 | 路径 | 技术栈 | 状态 |
| --- | --- | --- | --- |
| 协调服务端（M1） | [`server/`](server/) | Rust 2024 + Axum 0.8 + SQLite WAL | ✅ 已完成并通过单元与集成测试 |
| Android 客户端（M2） | [`clients/android/`](clients/android/) | Kotlin + Jetpack Compose + `MediaStore` + OkHttp | ✅ 已实现核心同步链路（需 Android Studio 编译） |
| iOS 客户端（M3） | [`clients/ios/`](clients/ios/) | Swift + SwiftUI + `PhotoKit` | 🚧 设计规划中（见目录 README） |
| HarmonyOS 7 客户端（M3） | [`clients/harmonyos/`](clients/harmonyos/) | ArkTS + ArkUI + `PhotoAccessHelper` | 🚧 设计规划中（见目录 README） |

### 项目结构

```text
immich-mesh-sync/
├── .env.example              # 环境变量配置模板
├── docker-compose.yml        # Docker Compose 部署配置
├── docs/
│   ├── protocol.md           # v1 同步协议规范
│   └── exif-strategy.md      # EXIF 与拍摄时间规范化策略
├── server/                   # Rust 协调服务端
│   ├── Cargo.toml
│   ├── Dockerfile
│   ├── src/
│   │   ├── api/              # HTTP 路由、Bearer 鉴权、Gzip 解压、流式上传/下载
│   │   ├── exifnorm/         # EXIF 解析、文件名时间提取、8h 视频校准、无损 JPEG EXIF 注入
│   │   ├── immich/           # Immich REST 客户端（含版本自适应）
│   │   ├── store/            # SQLite WAL 存储与 schema.sql
│   │   └── syncengine/       # 10 万级清单 Diff、熔断、查重、拉取与留存对账
│   └── tests/                # Mock Immich 端到端集成测试 & 10 万级性能测试
└── clients/
    ├── android/              # Android 原生薄壳客户端
    ├── ios/                  # iOS 原生薄壳说明（M3）
    └── harmonyos/            # HarmonyOS 7 原生薄壳说明（M3）
```

### 快速开始

#### 1. 准备环境变量

```bash
cp .env.example .env
# 编辑 .env，至少填写 SYNC_TOKEN、IMMICH_BASE_URL、IMMICH_API_KEY
```

#### 2. 方式 A：使用 Docker Compose 运行（推荐，支持 `amd64` / `arm64`）

```bash
docker compose up -d --build
```

> 提示：若 Immich 与本服务在同一台 Linux / ARM（如 RK3588 / RK3568）宿主机上，`IMMICH_BASE_URL` 请填 `http://host.docker.internal:2283` 或宿主机局域网 IP（不要填 `127.0.0.1`）。2GB～4GB 内存的 ARM 板卡建议在 `.env` 中设置 `CARGO_BUILD_JOBS=2` 避免编译 OOM。

#### 2. 方式 B：使用 Cargo 本地运行

要求 Rust `1.85+`（项目使用 `edition = "2024"`）：

```bash
export SYNC_TOKEN="replace-with-strong-secret"
export IMMICH_BASE_URL="http://127.0.0.1:2283"
export IMMICH_API_KEY="your-immich-api-key"

cd server
cargo run --release
```

#### 3. 健康检查与初始化已有 Immich 图库

```bash
# 健康检查（验证 Immich 连通性、版本探测与留存相册就绪状态）
curl http://127.0.0.1:8090/api/v1/health \
  -H "Authorization: Bearer $SYNC_TOKEN"

# 扫描已有 Immich 图库（timeline + archive）并写入协调服务 SQLite
curl -X POST http://127.0.0.1:8090/api/v1/admin/bootstrap-immich \
  -H "Authorization: Bearer $SYNC_TOKEN"
```

#### 4. 运行 Android 客户端

1. 用 **Android Studio** 打开 [`clients/android`](clients/android/)。
2. USB 连接 Android 真机直接运行（无需付费签名）。
3. 填写 `Coordinator 地址`（如 `http://192.168.x.x:8090`）、`SYNC_TOKEN` 和 `设备名称`，点击 **申请相册权限** 后点击 **一键同步**。

### 环境变量说明

| 变量名 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `SYNC_TOKEN` | 是 | — | 客户端访问 `/api/v1/*` 的 Bearer 鉴权密钥 |
| `IMMICH_BASE_URL` | 是 | — | Immich 服务地址（如 `http://127.0.0.1:2283`） |
| `IMMICH_API_KEY` | 是 | — | Immich API Key（需资产、相册与时间线权限） |
| `BIND_ADDR` | 否 | `0.0.0.0:8090` | 协调服务监听地址 |
| `COORDINATOR_PORT` | 否 | `8090` | Docker Compose 宿主机映射端口 |
| `DATA_DIR` | 否 | `./data` | SQLite 数据库（`coordinator.db`）与流式临时文件目录 |
| `RETENTION_ALBUM_NAME` | 否 | `本地已删-待复核` | 自动创建/复用的 Immich 留存相册名称 |
| `RETENTION_ALBUM_ID` | 否 | 空 | 可选：直接指定已有留存相册 UUID |
| `DELETE_CIRCUIT_BREAKER_ABS` | 否 | `50` | 删除熔断绝对数量阈值 |
| `DELETE_CIRCUIT_BREAKER_RATIO` | 否 | `0.05` | 删除熔断比例阈值（`0.05` = 5%） |
| `DEFAULT_TZ_OFFSET_SECONDS` | 否 | `28800` | 缺省时区偏移（秒，`28800` = `UTC+08:00`） |
| `RUST_LOG` | 否 | `coordinator=info,tower_http=info` | 日志级别过滤器 |

### 测试与检查

```bash
cd server
cargo test -- --nocapture
cargo clippy --all-targets
```

### 详细文档

- [同步协议规范 (`docs/protocol.md`)](docs/protocol.md)
- [EXIF 与拍摄时间规范化策略 (`docs/exif-strategy.md`)](docs/exif-strategy.md)
- [Android 客户端说明 (`clients/android/README.md`)](clients/android/README.md)
- [iOS 客户端规划 (`clients/ios/README.md`)](clients/ios/README.md)
- [HarmonyOS 7 客户端规划 (`clients/harmonyos/README.md`)](clients/harmonyos/README.md)

---

<a id="english"></a>

## English

Cross-platform (**Android / iOS / HarmonyOS 7**) full-mirror photo & video sync system designed for **100k+ media assets**, built on top of an existing **Immich** server.

### Key Features

- **Immich as the Single Source of Truth**: Reuses your existing Immich deployment for original media storage, SHA-1 deduplication, thumbnails, transcoding, search, and Web UI review.
- **Lightweight Coordinator (`server/`, Rust + Axum + SQLite WAL)**: Companion server-side brain running alongside Immich:
  - Tracks global asset lifecycle (`ACTIVE`, `ARCHIVED_RETENTION`, `DELETED_PERMANENT`) and per-device mappings (`(device_id, local_id) <-> immich_asset_id`).
  - Supports Gzip-compressed manifests and completes **100k-asset manifest diffs in under 1 second**.
  - **Non-Destructive Retention + Deletion Circuit Breaker**: Local deletions on a phone never hard-delete originals; assets are archived into a dedicated Immich retention album (default `本地已删-待复核`). Exceeding the safety threshold (`> 50` items or `> 5%`, or an empty manifest) forces explicit user confirmation. Unarchiving in Immich Web UI automatically restores assets back to `ACTIVE`.
  - **Immich Version Auto-Adaptation**: Automatically detects server version — uses `visibility: "archive"` on Immich v1.132+ / v2+, and falls back to `isArchived: true` on legacy versions.
  - **Canonical Capture Time & EXIF Normalization**: Resolves `canonical_taken_at` from valid EXIF, filename timestamps, and 8-hour video UTC-shift calibration; supports on-demand lossless APP1/EXIF injection for non-EXIF JPEGs (`?patch_exif=true`) with `hash_aliases` double-hash tracking to prevent re-upload loops.
  - **Strictly Ordered Ascending Pulls**: Pulls missing `ACTIVE` assets ordered by `(canonical_taken_at ASC, immich_asset_id ASC)` for consistent gallery timelines across devices, automatically catching older backdated uploads and restored assets.
  - **Constant-Memory Streaming**: Streams uploads and downloads end-to-end to handle multi-GB 4K videos safely.
- **Native Thin Shells (`clients/`)**: Foreground manual-trigger apps with zero complex local state machines.

### Component Status

| Component | Path | Tech Stack | Status |
| --- | --- | --- | --- |
| Coordinator Server (M1) | [`server/`](server/) | Rust 2024 + Axum 0.8 + SQLite WAL | ✅ Implemented & tested (unit + integration + 100k perf) |
| Android Client (M2) | [`clients/android/`](clients/android/) | Kotlin + Jetpack Compose + `MediaStore` + OkHttp | ✅ Core sync flow implemented (open in Android Studio) |
| iOS Client (M3) | [`clients/ios/`](clients/ios/) | Swift + SwiftUI + `PhotoKit` | 🚧 Planned (see client README) |
| HarmonyOS 7 Client (M3) | [`clients/harmonyos/`](clients/harmonyos/) | ArkTS + ArkUI + `PhotoAccessHelper` | 🚧 Planned (see client README) |

### Repository Layout

```text
immich-mesh-sync/
├── .env.example              # Environment variable template
├── docker-compose.yml        # Docker Compose deployment
├── docs/
│   ├── protocol.md           # Sync protocol v1 specification
│   └── exif-strategy.md      # EXIF & timestamp normalization strategy
├── server/                   # Rust Coordinator server
│   ├── Cargo.toml
│   ├── Dockerfile
│   ├── src/
│   │   ├── api/              # HTTP routes, Bearer auth, Gzip decompression, streaming I/O
│   │   ├── exifnorm/         # EXIF parsing, filename timestamps, 8h video fix, lossless JPEG EXIF patch
│   │   ├── immich/           # Immich REST client with automatic version adaptation
│   │   ├── store/            # SQLite WAL persistence & schema.sql
│   │   └── syncengine/       # 100k diff, circuit breaker, hash dedup, pull & retention reconciliation
│   └── tests/                # Mock-Immich E2E integration & 100k performance tests
└── clients/
    ├── android/              # Android native thin shell
    ├── ios/                  # iOS native thin shell plan (M3)
    └── harmonyos/            # HarmonyOS 7 native thin shell plan (M3)
```

### Quick Start

#### 1. Configure environment variables

```bash
cp .env.example .env
# Edit .env and set at least SYNC_TOKEN, IMMICH_BASE_URL, and IMMICH_API_KEY
```

#### 2. Option A: Run with Docker Compose (recommended, `amd64` & `arm64`)

```bash
docker compose up -d --build
```

> Tip: When Immich runs on the same Linux/ARM host (e.g., Rockchip RK3588/RK3568), set `IMMICH_BASE_URL` to `http://host.docker.internal:2283` or your host LAN IP instead of `127.0.0.1`. On 2–4 GB RAM ARM boards, set `CARGO_BUILD_JOBS=2` in `.env` to avoid OOM during compilation.

#### 2. Option B: Run locally with Cargo

Requires Rust `1.85+` (`edition = "2024"`):

```bash
export SYNC_TOKEN="replace-with-strong-secret"
export IMMICH_BASE_URL="http://127.0.0.1:2283"
export IMMICH_API_KEY="your-immich-api-key"

cd server
cargo run --release
```

#### 3. Health check & bootstrap existing Immich library

```bash
# Verify coordinator health, Immich connectivity, detected version, and retention album
curl http://127.0.0.1:8090/api/v1/health \
  -H "Authorization: Bearer $SYNC_TOKEN"

# Import existing Immich library (timeline + archive) into coordinator SQLite
curl -X POST http://127.0.0.1:8090/api/v1/admin/bootstrap-immich \
  -H "Authorization: Bearer $SYNC_TOKEN"
```

#### 4. Run the Android client

1. Open [`clients/android`](clients/android/) in **Android Studio**.
2. Connect an Android device over USB and run directly (no paid signing required).
3. Enter `Coordinator URL` (e.g. `http://192.168.x.x:8090`), `SYNC_TOKEN`, and `Device Name`, grant gallery permissions, and tap **一键同步**.

### Environment Variables

| Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `SYNC_TOKEN` | Yes | — | Bearer token required for all `/api/v1/*` endpoints |
| `IMMICH_BASE_URL` | Yes | — | Base URL of your Immich server (e.g. `http://127.0.0.1:2283`) |
| `IMMICH_API_KEY` | Yes | — | Immich API key with asset, album, and timeline permissions |
| `BIND_ADDR` | No | `0.0.0.0:8090` | Listen address for the coordinator server |
| `COORDINATOR_PORT` | No | `8090` | Host port mapping in `docker-compose.yml` |
| `DATA_DIR` | No | `./data` | Directory for SQLite database (`coordinator.db`) and temp files |
| `RETENTION_ALBUM_NAME` | No | `本地已删-待复核` | Immich album name used to hold locally deleted assets |
| `RETENTION_ALBUM_ID` | No | empty | Optional pre-existing Immich retention album UUID |
| `DELETE_CIRCUIT_BREAKER_ABS` | No | `50` | Max unconfirmed local deletions before tripping circuit breaker |
| `DELETE_CIRCUIT_BREAKER_RATIO` | No | `0.05` | Max unconfirmed deletion ratio (`0.05` = 5%) |
| `DEFAULT_TZ_OFFSET_SECONDS` | No | `28800` | Default timezone offset in seconds (`28800` = `UTC+08:00`) |
| `RUST_LOG` | No | `coordinator=info,tower_http=info` | Tracing log filter |

### Testing & Verification

```bash
cd server
cargo test -- --nocapture
cargo clippy --all-targets
```

### Documentation

- [Sync Protocol Specification (`docs/protocol.md`)](docs/protocol.md)
- [EXIF & Timestamp Normalization Strategy (`docs/exif-strategy.md`)](docs/exif-strategy.md)
- [Android Client Guide (`clients/android/README.md`)](clients/android/README.md)
- [iOS Client Plan (`clients/ios/README.md`)](clients/ios/README.md)
- [HarmonyOS 7 Client Plan (`clients/harmonyos/README.md`)](clients/harmonyos/README.md)
