# Roadmap / 项目路线图

**immich-mesh-sync** 致力于在现有 **Immich** 之上构建稳定、高速、无损、可自托管的跨平台全量相册镜像同步系统（面向 **10 万+ 照片与视频资产**）。

> 本文档记录已完成里程碑与后续迭代规划。欢迎通过 GitHub Issues 提交建议或认领任务。
>
> *This document tracks completed milestones and planned iterations. Feature requests and PRs are welcome via GitHub Issues.*

---

## ✅ 已完成里程碑 / Completed Milestones

### M1 — Rust 协调服务端 & 内置 Web 管理面板 (`server/`, `v0.1` – `v0.8`)
- [x] **轻量 SQLite WAL 状态机**：维护全局资产状态（`ACTIVE` / `ARCHIVED_RETENTION` / `DELETED_PERMANENT`）与逐设备本地映射。
- [x] **10 万级亚秒清单 Diff**：支持 Gzip 压缩清单与 64 MB 大图库请求体（已在 55k+ 真机图库实测通过）。
- [x] **非破坏性删除留存 + 熔断保护 + 幽灵资产自动清理**：本机删图自动归档至 Immich 留存相册；在 Immich 合并重复项或删除资产后，引导导入自动清理已消失的幽灵记录防止拉取 404。
- [x] **去 EXIF 纯图像流防重复查重（`payload_sha1`）**：对 JPEG/PNG 跳过 EXIF 等元数据块计算纯图像流 SHA-1，支持后台一键增量建索引，零误判自动关联「无 EXIF 旧图」与「已修 EXIF 云端原图」。
- [x] **内置 Web 管理控制台（`GET /`）**：同容器零额外依赖，支持查看 Immich 状态、设备列表、一键引导导入、后台图像流索引实时进度条与留存相册可视化缩略图复核/一键恢复。
- [x] **Immich v1 / v2 / v3.4 全版本自适应**与**魔数级无损 JPEG/PNG EXIF 注入**。
- [x] **多架构容器自动构建**：GitHub Actions 自动发布 `linux/amd64` + `linux/arm64` 镜像至 GHCR。

### M2 — Android 原生客户端 (`clients/android/`, `v0.6.0` – `v0.8`)
- [x] **Material You 4 标签界面**：同步 / 预览 / 日志 / 设置，支持暂停、继续、安全中止与并发参数调节。
- [x] **双通道并发同步 + 去 EXIF 纯图像流查重**：本地并发 SHA-1 + `payload_sha1` 去重、流式大文件上传、严格拍摄时间升序流水线拉取与完整性防坏图校验。
- [x] **智能相册路由与精准时间保留**：相机相册落盘 `DCIM/<Album>`、社交/截图相册落盘 `Pictures/<Album>`；接入所有文件访问权限精准保留 `mtime` 与 `DATE_TAKEN`，附带一键时间戳校准工具。
- [x] **全量可视化预览（云端拉取 + 本机上传逐相册勾选 + 本机已删待留存卡片）**：2 列相册封面卡片、3 列无限滚动缩略图网格与全屏灯箱。
- [x] **iOS 特殊 HEIC 64×64 本机解码探针 + 魔数级伪装格式 & EXIF 修补**：本机可解码的相机 SDR/HDR HEIC 100% 保留无损原图，解不开的苹果特殊 HEIC 自动兜底转 95% JPG 并保留原始 EXIF 与时区。
- [x] **自动签名 Release APK CI**：通过 GitHub Actions Secrets 正式签名并自动挂载到 Release（支持无缝覆盖升级）。

### M3a — 纯血鸿蒙 HarmonyOS 5/6/7 原生客户端 (`clients/harmonyos/`, `v0.7.0` – `v0.8`)
- [x] **纯 ArkTS + ArkUI 原生实现**：零第三方运行时依赖，完整实现 `v1` 协调同步协议，Bundle 标识 `com.6622.immichmeshsync`。
- [x] **高吞吐拉取流水线 + 去 EXIF 图像流查重**：`rcp` HTTP/1.1 Keep-Alive 连接池 + `TaskPool` 多核 `raw_sha1` & `payload_sha1` 校验 + 批量用户相册归册 + 每批次耗时遥测。
- [x] **iOS 特殊 HEIC 截图黑屏自动兜底（保留原画 HDR HEIC）**、**魔数级伪装格式 & 缺失 EXIF 修补**、**全量可视化预览（云端/本地逐相册勾选 + 本机已删待留存卡片）**。
- [x] **纯 GitHub Actions 官方 CLT + AGC 自动签名构建**。

---

## ⏸️ 暂搁置 / Paused

### M3b — iOS 原生客户端 (`clients/ios/`)
- [x] **纯 Swift + SwiftUI + `PhotoKit` 原生初版**与 **`macos-15` Xcode 16 自动打包 IPA 流水线**（Run `45805848242` 已编译通过）。
- [ ] **后续推进（暂搁置）**：待需要接入 iPhone 真机自签（Sideloadly / SideStore+私有 Anisette / 个人证书）时再继续真机实测与 Live Photo 适配。

---

## 🔜 近期规划 / Near-Term (`v0.8.x`)

- [ ] **HarmonyOS 正式 ACL Release 签名证书切换**
  - 完成华为 AGC `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` 正式 Release 权限审批后，由短期调试 Profile 平滑切换为长期 Release 签名。
- [ ] **服务端可选全分辨率 HEIC 兼容转码（Opt-in）**
  - 在 Coordinator 侧提供可选的 `libheif` / `ffmpeg` 高质量转码参数（如 `?heic_compat=standard_heic|jpg`），将 iOS 10-bit/4:4:4 特殊 HEIC 截图按 100% 原分辨率转为 Android / 鸿蒙通用兼容的标准 8-bit 4:2:0 `.heic` 或 `.jpg`。
- [ ] **HarmonyOS 本地已拉取时间校准工具**
  - 提供与 Android 对齐的一键校准已拉取资产时间工具。
- [ ] **显式 `Option<i32>` 时区语义增强**
  - 区分「EXIF 未携带时区偏移 (`None`)」与「显式位于 `UTC+00:00` (`Some(0)`)」，完善零时区旅行照片边界处理。
- [ ] **跨端动态照片（Live Photo / Moving Photo）配对同步**。

---

## 🚀 中期规划 / Mid-Term (`v0.9.x` — 日常无感化)

- [ ] **增量媒体库变更监听（告别每次全量扫描）**
  - 接入 Android `MediaStore` Generation 与 HarmonyOS `PhotoAccessHelper` 变更监听，将 5 万～10 万张图库的日常扫描缩短至毫秒级。
- [ ] **充电 + Wi-Fi 后台定时自动同步**
  - 基于 Android `WorkManager` 与 HarmonyOS `BackgroundTasksKit` 提供可选的无感后台增量同步。

---

## 🌐 长期愿景 / Long-Term (`v1.0+`)

- [ ] **多用户与多 Immich 图库隔离**
- [ ] **局域网 P2P 网格加速（可选）**
- [ ] **跨端自动化回归测试矩阵**
