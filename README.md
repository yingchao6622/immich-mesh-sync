# immich-mesh-sync

[![Release](https://img.shields.io/github/v/release/yingchao6622/immich-mesh-sync?color=2563eb)](https://github.com/yingchao6622/immich-mesh-sync/releases)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Server Rust CI](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/server-test.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/server-test.yml)
[![Docker Multi-Arch](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/docker-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/docker-build.yml)
[![Android APK](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/android-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/android-build.yml)
[![HarmonyOS HAP](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/harmonyos-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/harmonyos-build.yml)
[![iOS IPA](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/ios-build.yml/badge.svg)](https://github.com/yingchao6622/immich-mesh-sync/actions/workflows/ios-build.yml)

**中文 | [English](README.en.md) | [更新日志](CHANGELOG.md) | [Roadmap 路线图](ROADMAP.md)**

基于已有 **Immich** 服务端构建的跨平台（**Android / HarmonyOS 5·6·7 / iOS**）全量镜像相册同步系统，面向 **10 万+ 照片与视频资产**设计。

## 升级前请检查

- 建议为 Web 设置独立的 `ADMIN_TOKEN`。留空时管理接口仍接受 `SYNC_TOKEN`。分离后手机只填 `SYNC_TOKEN`，首次导入和全量对账请在 Web 操作。
- 先备份协调库和 Immich 原始数据，再升级服务端和客户端。旧客户端仍可上传和拉取，缺少完整扫描声明时不会产生归档候选。升级后请重新预览。
- 去重支持按匹配规则、时间差、相册迁移、实况保护和媒体类型组合筛选。同一次扫描可跨页勾选。S 级原文件一致组和严格复核的 A 级组可按筛选分批提交。B、C 级逐组确认，X 级禁止清理。相册迁移失败会阻止该组清理。回收站保留期限取决于 Immich 设置。
- 在「保留优先级」调整时间可信度、EXIF 完整度、分辨率和相册数量的顺序。点击一项可前移，应用后会清空选择并重建共享快照。偏好仅保存在当前浏览器。未改动任何拍摄时间。
- 可筛选「仅元数据冲突」。收藏、描述、GPS 或标签有差异时整组禁止清理。「待核对」表示扫描数据不完整，执行前会逐组读取详情，仍无法核实的组会跳过并计入失败。仅相册成员关系会迁移。
- 不勾选时点「预演全部匹配」，可查看整批 T1 等候选的副本大小、相册迁移量、冲突和待确认数量。勾选后点「预演已选」，会采用手动保留方案。预演只读取扫描快照，不启动清理。实际提交需再次确认。
- 时间工作台新增「文件名相差约 8 小时」，按文件名和索引时间的差值筛选，容差 60 秒。先核对建议方向，再选择单项或跨页修复。跨页应用跳过识别出的导出时间。修改或撤销时间后，请重新扫描去重分组。
- 在「T1 原图复核」中从小批量开始，暂停或重启后继续待检。正式复核逐组保存，执行前会再次读取组内原图。单文件默认上限 128 MiB（`DEDUP_AUDIT_MAX_MIB`），超过 8 MiB 使用临时文件。旧版用户可点「仅重试超限组」。超限、尾部附加数据、动态照片标记或哈希不符时会阻止清理。时间工作台的「原图时间复核」使用已复核组的明确 EXIF 时区与文件名交叉核对。
- 反馈去重问题时打开「诊断日志」，查看「检查结果」和「详细数据」，点击「导出 AI 诊断包」。可选「后台抽检原图」后再导出。无需逐组记录。详见[去重诊断说明](docs/dedup-diagnostics.md)。
- [分项进度和验证范围](docs/implementation-status.md) · [同步协议](docs/protocol.md)

## 目录

- [核心特性](#核心特性)
- [当前模块状态](#当前模块状态)
- [项目结构](#项目结构)
- [快速开始](#快速开始)
  - [1. 准备环境变量](#1-准备环境变量)
  - [2. 使用 Docker Compose 运行（推荐，支持 amd64 / arm64）](#2-使用-docker-compose-运行推荐支持-amd64--arm64)
  - [3. 使用 Cargo 本地运行](#3-使用-cargo-本地运行)
  - [4. 健康检查与初始化已有 Immich 图库](#4-健康检查与初始化已有-immich-图库)
  - [5. 运行 Android 客户端](#5-运行-android-客户端)
  - [6. 运行 HarmonyOS 5/6/7 客户端](#6-运行-harmonyos-567-客户端)
- [环境变量说明](#环境变量说明)
- [测试与检查](#测试与检查)
- [路线图与详细文档](#路线图与详细文档)

---

## 核心特性

- **以 Immich 为唯一事实源**：复用现有 Immich 负责原图存储、SHA-1 去重、缩略图、转码、搜索与 Web 端管理。
- **轻量协调服务（`server/`，Rust + Axum + SQLite WAL）**：与 Immich 并行部署的服务端大脑：
  - 维护全局资产状态（`ACTIVE`、`ARCHIVED_RETENTION`、`TRASHED`、`DELETED_PERMANENT`）与逐设备本地映射（`(device_id, local_id) <-> immich_asset_id`）。
  - 支持 Gzip 压缩清单与 64 MB 超大图库清单体，**10 万级清单 Diff 亚秒级完成**。
  - **非破坏性删除留存 + 删除熔断**：手机本地删图不会物理删除原图，而是归档到 Immich 留存相册（默认 `本地已删-待复核`）；单次删除超过绝对值或比例阈值（默认 `> 50` 张或 `> 5%`）或空清单时强制触发熔断确认；在 Immich Web 取消归档后自动恢复为 `ACTIVE`。
  - **兼容新旧版 Immich API**：自动探测服务器版本，完整兼容 Immich v1 / v2 / v3.4+。
  - **规范拍摄时间与魔数级无损 EXIF 注入**：统一解析 `canonical_taken_at`（支持 EXIF、文件名时间、视频 8 小时时区偏移校准），按文件真实字节魔数无损注入 JPEG `APP1` / PNG `eXIf` 头（`?patch_exif=true`）并保留原始时区偏移，配合 `hash_aliases` 双哈希防止二次回传死循环。
  - **严格升序全量拉取**：按 `(canonical_taken_at ASC, immich_asset_id ASC)` 顺序落盘，保持各端相册时间线一致，且自动补拉晚上传的历史旧照与从留存区恢复的照片。
  - **实况 / 动态照片端到端原生互通（纯 Rust 无损 ISOBMFF 重封装）**：拉取时自动过滤 iOS/鸿蒙实况照片的伴生 `.mov`/`.mp4` 避免重复落盘，通过零外部依赖纯 Rust `isobmff` 重封装器将 QuickTime `.mov` 无损重封装为 faststart ISO `.mp4`（不增大 Docker 镜像体积），按目标端自动合成为**鸿蒙原生动态照片（`PhotoSubtype.MOVING_PHOTO`，双向上传+拉取）**或 **Android Motion Photo 1.0（`*_MP.jpg` XMP `Container:Directory`）**。
  - **恒定内存流式传输**：服务端上传与下载均采用流式读写，支持数 GB 4K 视频。
- **原生薄壳客户端（`clients/`）**：Android（Jetpack Compose + AGP 9 / compileSdk 37.2）与纯血鸿蒙 HarmonyOS 5/6/7（ArkTS + ArkUI + `rcp` Keep-Alive + `TaskPool` + 后台 `dataTransfer` 长时保活）均已实现 4 标签可视化预览、按相册勾选上传/拉取、一键云端相册对账与高吞吐真机验证。

---

## 当前模块状态

| 模块 | 路径 | 技术栈 | 状态 |
| --- | --- | --- | --- |
| 协调服务端（M1） | [`server/`](server/) | Rust 2024 + Axum + SQLite WAL + Debian Trixie (`libheif`) | ✅ 已完成并通过 x86_64 与 ARM64 实测（GHCR 多架构镜像） |
| Android 客户端（M2） | [`clients/android/`](clients/android/) | Kotlin 2.4 + AGP 9.5 + Jetpack Compose + `MediaStore` + OkHttp 5 | ✅ 已完成并真机实测通过（Release 自动签名 APK） |
| HarmonyOS 5/6/7 客户端（M3a） | [`clients/harmonyos/`](clients/harmonyos/) | ArkTS + ArkUI + `PhotoAccessHelper` + `rcp` + `TaskPool` + `BackgroundTasksKit` | ✅ 已完成并真机实测通过（Release 自动构建无签名 HAP） |
| iOS 客户端（M3b） | [`clients/ios/`](clients/ios/) | Swift + SwiftUI + `PhotoKit` + `ImageIO` | 🧪 已实现完整同步链路与 GitHub Actions 自动打包 IPA（待真机实测） |

---

## 项目结构

```text
immich-mesh-sync/
├── README.md                 # 中文文档（当前文件）
├── README.en.md              # English Documentation
├── ROADMAP.md                # 项目路线图 / Project Roadmap
├── .env.example              # 环境变量配置模板
├── docker-compose.yml        # Docker Compose 部署配置
├── docs/
│   ├── protocol.md           # v1 同步协议规范
│   └── exif-strategy.md      # EXIF 与拍摄时间规范化策略
├── server/                   # Rust 协调服务端
│   ├── Cargo.toml
│   ├── Dockerfile
│   ├── src/
│   │   ├── api/              # HTTP 路由、Bearer 鉴权、Gzip 解压、流式上传/下载与实况伴生视频端点
│   │   ├── exifnorm/         # EXIF 解析、文件名时间提取、8h 视频校准、无损 JPEG/PNG EXIF 注入
│   │   ├── immich/           # Immich REST 客户端（含 v1/v2/v3 版本自适应）
│   │   ├── isobmff/          # 零依赖纯 Rust QuickTime .mov → faststart ISO .mp4 无损重封装器
│   │   ├── store/            # SQLite WAL 存储与 schema.sql
│   │   └── syncengine/       # 10 万级清单 Diff、熔断、查重、拉取与留存对账
│   └── tests/                # Mock Immich 端到端集成测试 & 10 万级性能测试
└── clients/
    ├── android/              # Android 原生客户端（M2）
    ├── harmonyos/            # 纯血鸿蒙 HarmonyOS 5/6/7 原生客户端（M3a）
    └── ios/                  # iOS 原生客户端规划（M3b）
```

---

## 快速开始

### 1. 准备环境变量

```bash
cp .env.example .env
# 编辑 .env，至少填写 SYNC_TOKEN、IMMICH_BASE_URL、IMMICH_API_KEY
```

### 2. 使用 Docker Compose 运行（推荐，支持 amd64 / arm64）

- **方式 A（推荐，免编译秒部署）**：GitHub Actions（[`.github/workflows/docker-build.yml`](.github/workflows/docker-build.yml)）会自动构建并推送 `linux/amd64` + `linux/arm64` 多架构镜像到 `ghcr.io/yingchao6622/immich-mesh-sync:latest`：
  ```bash
  docker compose pull && docker compose up -d
  ```
- **方式 B（本机源码编译，无需拉取镜像）**：
  ```bash
  docker compose up -d --build
  ```

**测试 PR 镜像** — 同仓库 PR 在打开、重新打开或更新提交时构建双架构镜像，发布到独立的 `pr-编号` 标签。来自 Fork 和 Dependabot 的 PR 仅验证构建。以 PR #1 为例，在测试环境的 `.env` 中添加以下配置，随后执行方式 A 的命令。

```dotenv
COORDINATOR_IMAGE=ghcr.io/yingchao6622/immich-mesh-sync:pr-1
```

移除该配置并再次执行方式 A 即可切回默认的 `latest` 镜像。测试前请单独备份数据，切回镜像不会回滚数据库。

> **Linux / RK ARM 设备提示**：
> - 若 Immich 与本服务在同一台宿主机（如 RK3588 / RK3568），`IMMICH_BASE_URL` 请填 `http://host.docker.internal:2283` 或宿主机局域网 IP（不要填 `127.0.0.1`）。
> - 使用方式 B 在 2GB～4GB 内存的 ARM 板卡本机编译时，建议在 `.env` 中设置 `CARGO_BUILD_JOBS=2` 避免编译 OOM。

### 3. 使用 Cargo 本地运行

要求最新稳定版 Rust（`edition = "2024"`，推荐 Rust `1.89+`）：

```bash
export SYNC_TOKEN="replace-with-strong-secret"
export ADMIN_TOKEN="replace-with-different-strong-secret"
export IMMICH_BASE_URL="http://127.0.0.1:2283"
export IMMICH_API_KEY="your-immich-api-key"

cd server
cargo run --release
```

### 4. Web 管理控制台与初始化已有 Immich 图库

启动后直接用浏览器打开 **`http://<宿主机IP>:8090/`**，输入 `ADMIN_TOKEN`（未配置时用 `SYNC_TOKEN`） 即可进入内置 **Web 管理控制台**（零额外容器）：
- 查看 Immich 连通状态、活跃 / 留存 / 已清理资产统计、去 EXIF 图像流索引覆盖率与已接入设备列表；
- 一键触发 **「引导导入 Immich（含自动清理已合并/删除的幽灵资产）」** 与 **「构建去 EXIF 图像流去重索引（`payload_sha1`）」**；
  - 索引支持选择 **1 路（低负载静音，默认，推荐 NAS）/ 2 路（均衡）/ 4 路（高速）** 并发，并可随时 **「停止索引」**：正在处理的文件会完成后再停，已写入的索引永久保留，下次点击即从断点增量继续；
- 带缩略图网格与高清灯箱可视化复核 **留存相册（`本地已删-待复核`）**，支持勾选一键恢复回活跃库。

也可以通过命令行触发健康检查与引导导入：

```bash
# 健康检查（验证 Immich 连通性、版本探测与留存相册就绪状态）
curl http://127.0.0.1:8090/api/v1/health \
  -H "Authorization: Bearer $SYNC_TOKEN"

# 扫描已有 Immich 图库（timeline + archive）写入 SQLite，并自动清理已合并/删除的幽灵记录
curl -X POST http://127.0.0.1:8090/api/v1/admin/bootstrap-immich \
  -H "Authorization: Bearer ${ADMIN_TOKEN:-$SYNC_TOKEN}"
```

> **存量旧机防重复同步指南**（此前在多台手机开过 Immich 官方 App 自动备份，或旧安卓里存有无 EXIF 原图）：
> 1. 先关闭各台手机上 **Immich 官方 App 的自动备份**（双向镜像统一交给 `immich-mesh-sync`）；
> 2. 在 Immich Web 的 **管理 → 任务 → 重复项检测** 跑一遍，并在 **实用工具 → 重复项** 合并历史重复图（优先保留带 EXIF 原图）；
> 3. 打开本服务 Web 控制台（`http://<宿主机IP>:8090/`），依次点击 **「引导导入 Immich（含清理幽灵）」** 与 **「构建图像流去重索引」**；
> 4. 再用 Android / HarmonyOS 客户端扫描预览（可按本地相册逐个勾选要上传的目录），相同画面仅缺 EXIF 的旧图将通过 `payload_sha1` 自动关联不重复上传；完成后可在 Android 端点击 **「校准已拉取时间」** 对齐本机相册日期。

### 5. 运行 Android 客户端

- **方式 A（推荐，直接下载正式签名 APK）**：从仓库 **Releases** 页面下载正式签名版 `immich-mesh-sync-android-release.apk` 直接安装（由 [`.github/workflows/android-build.yml`](.github/workflows/android-build.yml) 自动构建并挂载，支持后续无缝覆盖升级）。
- **方式 B（本地编译）**：用 **Android Studio** 打开 [`clients/android`](clients/android/)，USB 连接 Android 真机直接运行（或在 `clients/android` 下执行 `./gradlew assembleDebug`）。
- 首次打开后，填写 `Coordinator 地址`（如 `http://192.168.x.x:8090`）、`SYNC_TOKEN` 和 `设备名称`，授予相册与「所有文件访问权限」后点击 **预览同步** 或 **一键同步**。

### 6. 运行 HarmonyOS 5/6/7 客户端

- **方式 A（下载无签名 Release HAP 本地自签）**：由于华为 AGC 调试/个人证书内嵌开发者身份与真机 UDID，公开 **Releases** 页面提供由官方 Command Line Tools 编译好的无签名版 `immich-mesh-sync-harmonyos-unsigned.hap`。请参考 [`clients/harmonyos/README.md`](clients/harmonyos/README.md) 使用你自己的 AGC `.p12`/`.cer`/`.p7b` 本地签名后通过 `hdc install -r` 安装至真机。
- **方式 B（DevEco Studio 源码编译）**：使用 DevEco Studio 打开 [`clients/harmonyos`](clients/harmonyos/)，配置你自己的 `bundleName` 与 AGC 签名（勾选 `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` ACL 权限）后直接真机运行。

---

## 环境变量说明

| 变量名 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `SYNC_TOKEN` | 是 | — | 手机同步令牌 |
| `ADMIN_TOKEN` | 否 | 回退到 `SYNC_TOKEN` | 独立管理令牌，设置后必须与同步令牌不同 |
| `IMMICH_BASE_URL` | 是 | — | Immich 服务地址（Docker 同宿主机推荐 `http://host.docker.internal:2283`） |
| `IMMICH_API_KEY` | 是 | — | Immich API Key（需资产、相册与时间线权限） |
| `BIND_ADDR` | 否 | `0.0.0.0:8090` | 协调服务监听地址 |
| `COORDINATOR_PORT` | 否 | `8090` | Docker Compose 宿主机映射端口 |
| `DATA_DIR` | 否 | `./data` | SQLite 数据库（`coordinator.db`）与流式临时文件目录 |
| `RETENTION_ALBUM_NAME` | 否 | `本地已删-待复核` | 自动创建/复用的 Immich 留存相册名称 |
| `RETENTION_ALBUM_ID` | 否 | 空 | 可选：直接指定已有留存相册 UUID |
| `DELETE_CIRCUIT_BREAKER_ABS` | 否 | `50` | 删除熔断绝对数量阈值 |
| `DELETE_CIRCUIT_BREAKER_RATIO` | 否 | `0.05` | 删除熔断比例阈值（`0.05` = 5%） |
| `DEFAULT_TZ_OFFSET_SECONDS` | 否 | `28800` | 缺省时区偏移（秒，`28800` = `UTC+08:00`） |
| `AUTO_BOOTSTRAP_INTERVAL_MINS` | 否 | `0` | 定时自动引导导入 Immich 间隔（分钟，`0` 表示关闭；也可在 Web 控制台热修改并持久化） |
| `CARGO_BUILD_JOBS` | 否 | 自动 | 可选：限制 Docker 构建并发数（低内存 ARM 板卡建议设为 `2`） |
| `RUST_LOG` | 否 | `coordinator=info,tower_http=info` | 日志级别过滤器 |

---

## 测试与检查

```bash
cd server
cargo test -- --nocapture
cargo clippy --all-targets
```

---

## 路线图与详细文档

- [项目路线图 (`ROADMAP.md`)](ROADMAP.md)
- [English README (`README.en.md`)](README.en.md)
- [同步协议规范 (`docs/protocol.md`)](docs/protocol.md)
- [EXIF 与拍摄时间规范化策略 (`docs/exif-strategy.md`)](docs/exif-strategy.md)
- [Android 客户端说明 (`clients/android/README.md`)](clients/android/README.md)
- [HarmonyOS 5/6/7 客户端说明 (`clients/harmonyos/README.md`)](clients/harmonyos/README.md)
- [iOS 客户端说明 (`clients/ios/README.md`)](clients/ios/README.md)
- [参与贡献指南 (`CONTRIBUTING.md`)](CONTRIBUTING.md)
- [安全策略 (`SECURITY.md`)](SECURITY.md)

---

## 开源协议

本项目与上游 Immich 保持一致，基于 [**GNU Affero General Public License v3.0 (AGPL-3.0)**](LICENSE) 开源发布。
