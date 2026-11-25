# HarmonyOS Native Client (`clients/harmonyos`, M3)

Native **HarmonyOS 5 / 6 / 7（纯血鸿蒙）** Stage Model client built with pure **ArkTS + ArkUI + HarmonyOS SDK Kits** (zero third-party runtime dependencies), implementing the full [`docs/protocol.md`](../../docs/protocol.md) `v1` coordinator sync protocol.

## Features

- **4-Tab Native ArkUI Interface** (aligned with Android `v0.6.2+`):
  - **同步 (Sync)**: Permission check banner, live progress bar + throughput speed, Uploaded / Linked / Pulled / Archived counters, Pause / Resume / Safe Stop controls, Coordinator health check & Immich cloud index bootstrap.
  - **预览 (Visual Preview)**: 100% read-only dry-run scan → 2-column visual album cover cards (cloud pull albums + local upload albums), per-album checkboxes, 3-column infinite-scrolling thumbnail grids (`order=DESC`), full-screen high-res lightbox, and selective sync CTA.
  - **日志 (Logs)**: Timestamped live sync event console.
  - **设置 (Settings)**: Coordinator URL, Sync Token, Device Name, concurrency sliders, lossless JPEG/PNG EXIF injection toggle (`?patch_exif=true`), keep-screen-on toggle, and album sync options.
- **Native `@kit.MediaLibraryKit` (`PhotoAccessHelper`) Integration**:
  - Scans all local photos & videos with explicit `PhotoKeys` projection and maps user albums (`AlbumType.USER`) so uploads preserve album names.
  - Computes streaming 256 KB chunk SHA-1 via `@kit.CryptoArchitectureKit` (`cryptoFramework.createMd('SHA1')`) with O(1) memory.
  - Streams uploads (`http.MultiFormData` via `filePath`) and downloads (`requestInStream`) with strict `Content-Length`, SHA-1, and JPEG/PNG framing verification.
  - Writes pulled assets strictly in ascending shooting-time order via `MediaAssetChangeRequest.createAssetRequest` and links them into matching HarmonyOS user albums via `MediaAlbumChangeRequest.addAssets`.
  - Enforces the coordinator's deletion circuit breaker with an explicit confirmation dialog before archiving deletions into Immich's retention album.

## Required Permissions & AGC ACL

Declared in [`entry/src/main/module.json5`](entry/src/main/module.json5):

- `ohos.permission.INTERNET`, `ohos.permission.GET_NETWORK_INFO`
- `ohos.permission.READ_IMAGEVIDEO` *(ACL restricted — enable in AGC Debug/Release Profile)*
- `ohos.permission.WRITE_IMAGEVIDEO` *(ACL restricted — enable in AGC Debug/Release Profile)*
- `ohos.permission.MEDIA_LOCATION` *(optional — preserves original EXIF GPS metadata on upload)*

## Pure GitHub Actions CI Setup (One-Time)

Because Huawei gates `commandline-tools-linux` downloads behind a developer login and requires AGC-issued signing profiles, complete these two one-time steps to enable fully automatic GitHub Actions `.hap` builds & Releases:

### Step 1 — Push Private Toolchain Image to GHCR

1. Download **Command Line Tools for HarmonyOS (Linux x64)** (`commandline-tools-linux-x64-*.zip`) from [Huawei Developer Portal](https://developer.huawei.com/consumer/cn/download/).
2. Place the `.zip` into `clients/harmonyos/ci/` and build/push a **private** GHCR image:
   ```bash
   cd clients/harmonyos/ci
   docker build -f Dockerfile.toolchain -t ghcr.io/<your-github-user>/harmonyos-toolchain:latest .
   docker push ghcr.io/<your-github-user>/harmonyos-toolchain:latest
   ```
   *(GHCR supports multi-GB images via chunked Docker layer uploads and keeps private packages private for free under personal accounts.)*
3. In GitHub repo **Settings → Secrets and variables → Actions**:
   - **Variables** → add `HARMONY_TOOLCHAIN_IMAGE` = `ghcr.io/<your-github-user>/harmonyos-toolchain:latest`
   - **Secrets** → if the GHCR package lives outside this repo, add `HARMONY_GHCR_TOKEN` (PAT with `read:packages`).

### Step 2 — Upload AGC Signing Secrets

In Huawei AppGallery Connect (AGC), create a keystore (`.p12`), certificate (`.cer`), and Debug/Release Profile (`.p7b`, including your phone's UDID + `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` ACL permissions), then add these **GitHub Actions Secrets** (isolated from PR builds):

| Secret | Value |
| :--- | :--- |
| `HARMONY_P12_BASE64` | `base64 -w 0 release.p12` |
| `HARMONY_CER_BASE64` | `base64 -w 0 release.cer` |
| `HARMONY_P7B_BASE64` | `base64 -w 0 release.p7b` |
| `HARMONY_KEYSTORE_PASSWORD` | Keystore password |
| `HARMONY_KEY_ALIAS` | Key alias inside `.p12` |
| `HARMONY_KEY_PASSWORD` | Key password |

### Installing the Signed `.hap` on Pure HarmonyOS

Download `immich-mesh-sync-harmonyos-signed.hap` from GitHub Releases and install via USB or wireless `hdc`:

```bash
hdc install -r immich-mesh-sync-harmonyos-signed.hap
```
