# Roadmap / 项目路线图

**immich-mesh-sync** 致力于在现有 **Immich** 之上构建稳定、高速、无损、可自托管的跨平台全量相册镜像同步系统（面向 **10 万+ 照片与视频资产**）。

> 本文档记录已完成里程碑与后续迭代规划。欢迎通过 GitHub Issues 提交建议或认领任务。
>
> *This document tracks completed milestones and planned iterations. Feature requests and PRs are welcome via GitHub Issues.*

---

## ✅ 已完成里程碑 / Completed Milestones

### M1 — Rust 协调服务端 (`server/`, `v0.1` – `v0.7.0`)
- [x] **轻量 SQLite WAL 状态机**：维护全局资产状态（`ACTIVE` / `ARCHIVED_RETENTION` / `DELETED_PERMANENT`）与逐设备本地映射。
- [x] **10 万级亚秒清单 Diff**：支持 Gzip 压缩清单与 64 MB 大图库请求体（已在 55k+ 真机图库实测通过）。
- [x] **非破坏性删除留存 + 熔断保护**：本机删图自动归档至 Immich 留存相册（默认 `本地已删-待复核`），超过绝对数或比例阈值触发熔断确认；在 Immich 取消归档后自动恢复。
- [x] **Immich v1 / v2 / v3.4 全版本自适应**：自动识别 `visibility: "archive"` 与 `isArchived`、v3 时间线分桶枚举相册与 `/api/search/metadata` 历史图库引导导入。
- [x] **规范拍摄时间与魔数级无损 EXIF 注入**：支持 EXIF 解析、文件名时间提取、视频 8 小时时区校准，按文件真实字节魔数（`FF D8` / `\x89PNG`）无损注入 JPEG `APP1` / PNG `eXIf` 并保留原始时区偏移。
- [x] **可视化预览与鉴权缩略图代理**：提供云端全量相册统计、分页明细与鉴权缩略图代理接口。
- [x] **多架构容器自动构建**：GitHub Actions 自动发布 `linux/amd64` + `linux/arm64` 镜像至 GHCR。

### M2 — Android 原生客户端 (`clients/android/`, `v0.6.0` – `v0.7.1`)
- [x] **Material You 4 标签界面**：同步 / 预览 / 日志 / 设置，支持暂停、继续、安全中止与并发参数调节。
- [x] **双通道并发同步**：本地并发 SHA-1 去重、流式大文件上传、严格拍摄时间升序流水线拉取与完整性防坏图校验。
- [x] **智能相册路由与精准时间保留**：相机相册落盘 `DCIM/<Album>`、社交/截图相册落盘 `Pictures/<Album>`；接入所有文件访问权限精准保留 `mtime` 与 `DATE_TAKEN`，附带一键时间戳校准工具。
- [x] **全量可视化预览（含本机已删待留存卡片）**：2 列相册封面卡片、本机已删待留存缩略图卡片与熔断提示、3 列无限滚动缩略图网格与全屏灯箱。
- [x] **iOS 特殊 HEIC 64×64 本机解码探针 + 魔数级伪装格式 & EXIF 修补**：与鸿蒙双端能力拉齐——本机可解码的相机 SDR/HDR HEIC **100% 保留无损原图**，解不开的苹果特殊 HEIC 自动兜底转 95% JPG 并保留原始 EXIF 与时区；自动修正 QQ/微信把 JPEG 存成 `.png` 等伪装后缀并补全缺失 `DateTimeOriginal`。
- [x] **自动签名 Release APK CI**：通过 GitHub Actions Secrets 正式签名并自动挂载到 Release（支持无缝覆盖升级）。

### M3a — 纯血鸿蒙 HarmonyOS 5/6/7 原生客户端 (`clients/harmonyos/`, `v0.7.0` – `v0.7.1`)
- [x] **纯 ArkTS + ArkUI 原生实现**：零第三方运行时依赖，完整实现 `v1` 协调同步协议，Bundle 标识 `com.6622.immichmeshsync`。
- [x] **高吞吐拉取流水线**：`@kit.RemoteCommunicationKit` (`rcp`) HTTP/1.1 Keep-Alive 连接池 + `@Concurrent` `TaskPool` 多核 SHA-1 校验（单文件校验 ~18ms）+ 批量 `MediaAlbumChangeRequest.addAssets` 归册 + 每批次耗时遥测。
- [x] **iOS 特殊 HEIC 截图黑屏自动兜底（保留原画 HDR HEIC）**：对 `.heic`/`.heif` 执行 64×64 原生 `ImageKit` 解码探针——正常相机 SDR/双层 HDR HEIC **100% 保持无损原文件入库**，仅对鸿蒙解码器黑屏/不可解码的苹果特殊 HEIC 自动转码为 95% JPG 并保留原始拍摄时间与时区。
- [x] **伪装扩展名魔数识别与缺失 EXIF 修补**：自动识别 QQ/微信把 JPEG 存成 `.png` 等伪装文件，修正真实扩展名并补全 `DateTimeOriginal`，修复跨时区 `+8h` 偏移与相册日期错乱。
- [x] **全量可视化预览（含本机已删待留存卡片）**：支持云端待拉取相册、本地待上传相册及「本机已删 · 待留存」缩略图卡片、分页网格与全屏灯箱。
- [x] **纯 GitHub Actions 官方 CLT + AGC 自动签名构建**：基于华为官方 Linux Command Line Tools 与 Secrets 隔离机制自动产出签名版/未签名版 `.hap`。

---

## 🚧 进行中 / In Progress (`v0.8.0`)

### M3b — iOS 原生客户端 (`clients/ios/`)
- [x] **纯 Swift + SwiftUI + `PhotoKit` 原生架构**：零第三方运行时依赖，完整实现 `v1` 协议与 Android / HarmonyOS 双端全功能拉齐（含 4 标签 UI、「本机已删 · 待留存」可视化卡片、魔数伪装格式修正、无损 `ImageIO` EXIF 补写、自动创建并归入 iOS 相册与本地元数据扫描缓存）。
- [x] **GitHub Actions `macos-15` 自动构建 IPA 流水线**：基于 XcodeGen 自动编译产出 `immich-mesh-sync-ios-unsigned.ipa`（支持 AltStore / SideStore / Sideloadly / TrollStore 安装）。
- [ ] **iOS 真机全量实测验证**：验证 5 万+ 图库首扫速度、4K 大视频上传、升序入库与 iOS 相册归类表现，完成实测后发布 `v0.8.0` 正式版。
- [ ] **Live Photo（实况照片）与 ProRAW 原生配对往返同步**。

---

## 🔜 近期规划 / Near-Term (`v0.8.x` — 体验打磨组合包)

- [ ] **HarmonyOS 正式 ACL Release 签名证书切换**
  - 完成华为 AGC `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` 正式 Release 权限审批后，由短期调试 Profile 平滑切换为长期 Release 签名。
- [ ] **服务端可选全分辨率 HEIC 兼容转码（Opt-in）**
  - 在 Coordinator 侧提供可选的 `libheif` / `ffmpeg` 高质量转码参数（如 `?heic_compat=standard_heic|jpg`），将 iOS 10-bit/4:4:4 特殊 HEIC 截图按 100% 原分辨率转为 Android / 鸿蒙通用兼容的标准 8-bit 4:2:0 `.heic` 或 `.jpg`，无需依赖 Immich 预览图分辨率。
- [ ] **上传侧按本地相册勾选过滤与目录忽略规则**
  - 支持在客户端预览与设置中按本地相册勾选上传或忽略特定目录（如缓存图、表情包目录）。
- [ ] **HarmonyOS 本地已拉取时间校准工具**
  - 提供与 Android 对齐的一键校准已拉取资产时间工具。
- [ ] **显式 `Option<i32>` 时区语义增强**
  - 在协议与数据库中区分「EXIF 未携带时区偏移 (`None`)」与「显式位于 `UTC+00:00` (`Some(0)`)」，完善英国/爱尔兰/冰岛/葡萄牙等零时区旅行照片的边界处理。
- [ ] **跨端动态照片（Live Photo / Moving Photo）配对同步**
  - 打通 Android / HarmonyOS / iOS / Immich 之间的实况照片（静态图 + 短视频配对）关联同步。

---

## 🚀 中期规划 / Mid-Term (`v0.9.x` — 日常无感化)

- [ ] **增量媒体库变更监听（告别每次全量扫描）**
  - 接入 Android `MediaStore` Generation、HarmonyOS `PhotoAccessHelper` 变更监听与 iOS `PHChange` 增量游标，将 5 万～10 万张图库的日常同步扫描时间从数秒缩短至毫秒级。
- [ ] **充电 + Wi-Fi 后台定时自动同步**
  - 分别基于 Android `WorkManager`、HarmonyOS `BackgroundTasksKit` 与 iOS `BGProcessingTask` 提供可选的无感后台增量同步（默认仍保持可控，支持仅在充电且连接指定 Wi-Fi 时运行）。

---

## 🌐 长期愿景 / Long-Term (`v1.0+` — 管理面板与网格扩展)

- [ ] **Coordinator Web 管理面板**
  - 内置轻量 Web UI：查看已接入设备状态、历史同步记录、吞吐曲线，并支持一站式可视化复核「本地已删-待复核」留存资产（一键恢复或永久清理）。
- [ ] **多用户与多 Immich 图库隔离**
  - 单台 Coordinator 容器支持多个家庭成员账号与独立 Immich API Key / SQLite 命名空间。
- [ ] **局域网 P2P 网格加速（可选）**
  - 当 Immich 位于公网或带宽受限时，同一局域网内的两台手机可直接点对点传输已校验 SHA-1 的原图块，Immich 仍作为唯一元数据与事实源。
- [ ] **跨端自动化回归测试矩阵**
  - 构建覆盖「多端并发修改 / 删除熔断 / 留存恢复 / 跨时区拍摄 / 异构 HEIC 与伪装 PNG」的全链路自动化回归测试套件。
