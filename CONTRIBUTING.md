# Contributing Guide / 贡献指南

感谢关注与参与 **immich-mesh-sync**！提交 PR 或参与开发前可参考以下约定：

## 1. 本地开发与验证命令

### 协调服务端（`server/`，Rust 2024）
```bash
cd server
cargo clippy --all-targets -- -D warnings
cargo test
```
> 要求 `cargo clippy` **0 警告**且全部单元与端到端集成测试（含 10 万级资产 Diff 与 ISOBMFF 实况重封装测试）通过。

### Android 客户端（`clients/android/`，JDK 21 + Gradle 9.9 + AGP 9.5）
```bash
cd clients/android
./gradlew assembleDebug
```

### HarmonyOS 5/6/7 客户端（`clients/harmonyos/`，ArkTS Stage 模型）
- 使用 **DevEco Studio** 或华为官方 **Command Line Tools (`hvigorw`)** 打开并编译 `entry` 模块（严格遵循 ArkTS 静态类型规范，不使用 `any` / 未类型化对象字面量）。

### iOS 客户端（`clients/ios/`，SwiftUI + XcodeGen）
```bash
cd clients/ios
xcodegen generate
open ImmichMeshSync.xcodeproj
```

## 2. 协议与数据安全红线

- **非破坏性原则**：任何常规同步流程**严禁**物理删除 Immich 云端原图或未经系统弹窗确认静默删除手机本机照片；本地删除必须走留存相册（`ARCHIVED_RETENTION`）与熔断阈值校验。
- **向后兼容**：新增 SQLite 表结构或 JSON 协议字段须保证存量部署**零停机自动平滑迁移**（使用 `ALTER TABLE ... ADD COLUMN` 幂等检查与 `#[serde(default)]`）。
- **隐私红线**：严禁提交任何真实 Token、API Key、内网/公网真实地址、个人证书（`.p12`/`.cer`/`.p7b`/`.jks`）或真机 UDID。

## 3. 提交信息规范（Conventional Commits）

为配合 [`.github/release.yml`](.github/release.yml) 生成清晰的 Release Changelog，请使用语义化前缀：
- `feat(server|android|harmonyos|ios): ...` — 新特性
- `perf(...): ...` — 性能与内存优化
- `fix(...): ...` — 缺陷修复
- `chore(...)` / `ci(...)` / `docs(...)` — 维护、构建与文档更新
