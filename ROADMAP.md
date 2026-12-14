# Roadmap / 项目路线图

当前开发分支请参阅[方案三分项进度和验证记录](docs/implementation-status.md)。以下历史里程碑以对应发行版为准。

**immich-mesh-sync** 致力于在现有 **Immich** 之上构建稳定、高速、无损、可自托管的跨平台全量相册镜像同步系统（面向 **10 万+ 照片与视频资产**）。

> 本文档记录已完成里程碑与后续迭代规划。欢迎通过 GitHub Issues 提交建议或认领任务。
>
> *This document tracks completed milestones and planned iterations. Feature requests and PRs are welcome via GitHub Issues.*

---

## ✅ 已完成里程碑 / Completed Milestones

### M1 — Rust 协调服务端 & 内置 Web 管理面板 (`server/`, `v0.1` – `v0.10`)
- [x] **轻量 SQLite WAL 状态机**：维护全局资产状态（`ACTIVE` / `ARCHIVED_RETENTION` / `DELETED_PERMANENT`）与逐设备本地映射。
- [x] **10 万级亚秒清单 Diff**：支持 Gzip 压缩清单与 64 MB 大图库请求体（已在 55k+ 真机图库实测通过）。
- [x] **非破坏性删除留存 + 熔断保护 + 幽灵资产自动清理**：本机删图自动归档至 Immich 留存相册；在 Immich 合并重复项或删除资产后，引导导入自动清理已消失的幽灵记录防止拉取 404。
- [x] **去 EXIF 纯图像流防重复查重（`payload_sha1`）**：对 JPEG/PNG 跳过 EXIF 等元数据块计算纯图像流 SHA-1，支持后台 1/2/4 并发一键增量建索引与随时暂停，零误判自动关联「无 EXIF 旧图」与「已修 EXIF 云端原图」。
- [x] **内置 Web 管理控制台（`GET /`）**：同容器零额外依赖，支持查看 Immich 状态、设备列表与过期设备清理、一键/定时自动引导导入（支持关闭 / 1h / 6h / 24h 持久化调度）、后台图像流索引实时进度条、留存相册可视化缩略图复核/一键恢复/软删除至 Immich 回收站，以及服务端实时日志查看器。
- [x] **服务端可选全分辨率 HEIC 兼容转码（`?heic_compat=jpg`）**：升级至 Debian Trixie（`libheif 1.23`），当 Android / 鸿蒙本机解码探针无法解码 iOS 特殊 HEIC（如 10-bit PQ / 4:4:4 截图）时按需按 100% 原分辨率转为 Q95 JPG 并保留 EXIF（限流 2 并发）。
- [x] **零依赖纯 Rust ISOBMFF 实况照片无损重封装（`server/src/isobmff/`）**：自动过滤实况伴生视频避免重复拉取，提供 `GET /api/v1/sync/live-video/{id}` 将 Apple QuickTime `.mov` 无损重封装为 faststart ISO `.mp4`（不增大 Docker 镜像体积），支持上传双部件自动关联 `livePhotoVideoId`。
- [x] **显式 `Option<i32>` 时区语义增强**与 **Immich v1 / v2 / v3.4 全版本自适应**、**魔数级无损 JPEG/PNG EXIF 注入**。
- [x] **多架构容器自动构建**：GitHub Actions 自动发布 `linux/amd64` + `linux/arm64` 镜像至 GHCR。

### M2 — Android 原生客户端 (`clients/android/`, `v0.6.0` – `v0.11`)
- [x] **Material You 4 标签界面**：同步 / 预览 / 日志 / 设置，支持暂停、继续、安全中止与并发参数调节，升级至 AGP 9.5 + Gradle 9.9 + Kotlin 2.4 + compileSdk 37.2 / targetSdk 36 + Compose BOM 2026.11 + OkHttp 5.5（全工程 0 编译警告）。
- [x] **双通道并发同步 + 去 EXIF 纯图像流查重 + 前台服务长时保活**：本地并发 SHA-1 + `payload_sha1` 去重、流式大文件上传、严格拍摄时间升序流水线拉取与完整性防坏图校验，并接入 `dataSync` 前台服务（`SyncForegroundService`）在切后台期间持续保活与节流展示实时进度。
- [x] **智能相册路由、一键云端相册对账与精准时间保留**：相机相册落盘 `DCIM/<Album>`、社交/截图相册落盘 `Pictures/<Album>`；支持按需「同步云端相册」无损移动已拉取文件至最新云端相册；接入所有文件访问权限精准保留 `mtime` 与 `DATE_TAKEN`，附带一键时间戳校准工具。
- [x] **Android 原生 Motion Photo 1.0 合成**：拉取云端实况照片时自动嵌入 `GCamera:MotionPhoto="1"` + `Container:Directory` XMP 元数据并追加无损重封装 MP4 尾流，命名 `*_MP.jpg`，系统相册与 Google Photos 原生播放动态效果。
- [x] **全量可视化预览（云端拉取 + 本机上传逐相册勾选 + 实况/视频角标 + 本机已删待留存 + 跨设备待清理本机副本）**：2 列相册封面卡片、3 列无限滚动缩略图网格与全屏灯箱；跨设备已删照片仅在用户显式点击「一键清理 / 逐张挑选清理」并通过原生系统批量确认弹窗（`MediaStore.createDeleteRequest`）后才删除本机副本，常规同步绝不自动删本机。
- [x] **iOS 特殊 HEIC 64×64 本机解码探针 + 服务端全分辨率转码兜底**：本机可解码的相机 SDR/HDR HEIC 100% 保留无损原图，解不开的苹果特殊 HEIC 优先拉取服务端全分辨率 Q95 JPG（不可用时自动降级 Immich `preview`）并保留原始 EXIF 与时区。
- [x] **自动签名 Release APK CI**：通过 GitHub Actions Secrets 正式签名并自动挂载到 Release（支持无缝覆盖升级）。

### M3a — 纯血鸿蒙 HarmonyOS 5/6/7 原生客户端 (`clients/harmonyos/`, `v0.7.0` – `v0.11`)
- [x] **纯 ArkTS + ArkUI 原生实现**：零第三方运行时依赖，完整实现 `v1` 协调同步协议，Bundle 标识 `com.6622.immichmeshsync`。
- [x] **高吞吐拉取流水线 + 去 EXIF 图像流查重 + 后台数据传输保活**：`rcp` HTTP/1.1 Keep-Alive 连接池 + `TaskPool` 多核 `raw_sha1` & `payload_sha1` 校验 + `BackgroundTasksKit` (`dataTransfer`) 后台长时保活与节流进度通知 + 一键云端相册对账。
- [x] **鸿蒙原生动态照片（`PhotoSubtype.MOVING_PHOTO`）双向互通**：拉取 iOS/鸿蒙云端实况照片时合成原生动态照片（含降级静态图兜底）；上传本机动态照片时自动提取伴生视频随原图一并上传并关联至 Immich；预览网格支持 `◉ 实况` 角标展示。
- [x] **iOS 特殊 HEIC 截图黑屏全分辨率兜底（保留原画 HDR HEIC）**、**魔数级伪装格式 & 缺失 EXIF 修补**、**全量可视化预览（云端/本地逐相册勾选 + 本机已删待留存 + 跨设备待清理本机副本安全移入系统回收站）**。
- [x] **纯 GitHub Actions 官方 CLT 自动构建无签名 Release HAP**（因华为 AGC 证书/Profile 内嵌开发者身份与真机 UDID，公开仓库仅发布无签名 HAP 供自签安装）。

---

## ⏸️ 暂搁置 / Paused

### M3b — iOS 原生客户端 (`clients/ios/`)
- [x] **纯 Swift + SwiftUI + `PhotoKit` 原生初版**与 **`macos-26` Xcode 26 自动打包 IPA 流水线**（已编译通过）。
- [ ] **后续推进（暂搁置）**：待接入 iPhone 真机自签（Sideloadly / SideStore / 个人证书）时，补齐 `v0.8`–`v0.11` 新增特性（`payload_sha1` 去 EXIF 查重、跨设备待清理本机副本 UI、云端相册一键对账、`PHLivePhoto` 双向实况照片互通）并完成真机实测。

---

## 🔜 近期规划：跨端细节补齐 / Cross-Platform Polish (`v0.11.x`+)

- [ ] **HarmonyOS 正式 ACL Release 签名证书切换**（华为 AGC 审核中）
  - 待华为 AGC `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` 正式 Release 权限审批通过后，本地自签由调试 Profile 平滑切换为长期 Release 签名。
- [ ] **非 H.264/HEVC 罕见编码实况视频可选转码兜底（低优按需）**
  - 当前纯 Rust `isobmff` 零转码重封装已覆盖 99%+ iOS / 鸿蒙实况照片且不增大镜像体积；仅当实测遇到非标编码伴生视频无法播放时，提供可选 `ffmpeg` / 局域网伴侣转码兜底。
- [ ] **Android 定制相机私有动态照片尾流拆解上传（按需）**
  - 拉取侧已支持合成标准 Motion Photo 1.0（`*_MP.jpg`），上传标准 XMP 动态照片时 Immich 服务端可直接自动解包；若遇到部分国产定制 ROM 私有尾流格式 Immich 无法识别，可在客户端上传前主动拆出尾部 MP4 走 `live_photo_video` 双部件关联上传。
- [ ] **HarmonyOS 存量无 EXIF 已入库旧图时间修复辅助（按需）**
  - 鸿蒙 `PhotoAccessHelper` 沙箱禁止直接修改已有资产文件 `mtime`，图库时间线以 EXIF `DateTimeOriginal` 为准（新拉取资产已自动补齐）；针对早期无 EXIF 入库旧图，可按需提供「生成带 EXIF 副本 + 用户确认移入系统回收站」的一键修复辅助。

---

## 🚀 中期规划：日常体验进阶 / Seamless Daily UX

- [ ] **增量媒体库变更监听（毫秒级秒扫）**
  - 接入 Android `MediaStore.getGeneration` 与 HarmonyOS `PhotoAccessHelper` 变更通知并持久化本地元数据快照，在无变更或少量新拍照片时跳过全盘分页遍历，将 5 万～10 万张图库的日常扫描压缩至毫秒级。
- [ ] **充电 + 指定局域网 Wi-Fi 后台定时自动同步**
  - 基于 Android `WorkManager` 与 HarmonyOS `WorkScheduler` 提供可选的「插电且连接家庭 Wi-Fi 时每日自动增量同步」。

---

## 🌐 长期愿景 / Long-Term (`v1.0+`)

- [ ] **多用户与多 Immich 图库隔离**（单协调器容器映射多家庭成员独立 Immich API Key）
- [ ] **局域网 P2P 网格加速（可选）**
- [ ] **跨端自动化回归测试矩阵**
