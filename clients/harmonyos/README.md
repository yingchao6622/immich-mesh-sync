# HarmonyOS Native Client (`clients/harmonyos`, M3)

Native **HarmonyOS 5 / 6 / 7（纯血鸿蒙）** Stage Model client built with pure **ArkTS + ArkUI + HarmonyOS SDK Kits** (zero third-party runtime dependencies), implementing the full [`docs/protocol.md`](../../docs/protocol.md) `v1` coordinator sync protocol.

## Features

- **4-Tab Native ArkUI Interface**:
  - **同步 (Sync)**: Permission check banner, live progress bar + throughput speed, Uploaded / Linked / Pulled / Archived counters, Pause / Resume / Safe Stop controls, Coordinator health check, Immich cloud index bootstrap, and one-tap **Sync Cloud Albums** (`reconcileCloudAlbums`).
  - **预览 (Visual Preview)**: 100% read-only dry-run scan → 2-column visual album cover cards (cloud pull albums + local upload albums with per-album checkboxes), **「本机已删 · 待留存」** preview, **「云端已删 · 待清理本机副本」** safe cross-device trash confirmation (`MediaAssetChangeRequest.deleteAssets`), 3-column infinite-scrolling thumbnail grids (`order=DESC`) with `◉ 实况` Live Photo badges, and full-screen high-res lightbox.
  - **日志 (Logs)**: Timestamped live sync event console with one-tap copy & clear actions.
  - **设置 (Settings)**: Coordinator URL, Sync Token (with password visibility toggle & native `PasteButton` one-tap pairing fill), Device Name, concurrency sliders, lossless JPEG/PNG EXIF injection toggle (`?patch_exif=true`), HDR/special HEIC compatibility toggle, keep-screen-on toggle, and album sync options.
- **Native HarmonyOS SDK Kits Integration**:
  - Scans `USER` + `SOURCE` (API 23+/26+) albums via `@kit.MediaLibraryKit` (`PhotoAccessHelper`) and computes parallel `raw_sha1` + metadata-stripped JPEG/PNG `payload_sha1` via `@kit.ArkTS` `TaskPool` + `@kit.CryptoArchitectureKit`.
  - High-throughput HTTP/1.1 Keep-Alive connection pooling via `@kit.RemoteCommunicationKit` (`rcp`) with strict `Content-Length`, SHA-1, magic-byte format sniffing, and JPEG/PNG framing verification.
  - **Bidirectional Native Moving Photo (`PhotoSubtype.MOVING_PHOTO`)**: Pulls iOS/HarmonyOS Live Photos with coordinator-remuxed faststart MP4s into native HarmonyOS Moving Photos (with safe still-photo fallback), and exports local Moving Photo video streams via `MediaAssetManager.requestMovingPhoto` on upload to preserve `livePhotoVideoId` in Immich.
  - **Continuous Background Keep-Alive (`BackgroundKeepAlive.ets`)**: Uses `@kit.BackgroundTasksKit` (`dataTransfer`) + throttled `@kit.NotificationKit` live progress notifications so large syncs continue smoothly when minimized.
  - **Apple Special HEIC Rescue**: Native PixelMap decode probe preserves normal camera SDR/HDR HEIC originals while rescuing undecodable iOS HEICs via full-resolution server Q95 JPG transcoding (`?heic_compat=jpg`) with exact EXIF & timezone preservation.

## Required Permissions & AGC ACL

Declared in [`entry/src/main/module.json5`](entry/src/main/module.json5):

- `ohos.permission.INTERNET`, `ohos.permission.GET_NETWORK_INFO`
- `ohos.permission.KEEP_BACKGROUND_RUNNING` *(continuous `dataTransfer` background sync keep-alive)*
- `ohos.permission.READ_IMAGEVIDEO` *(ACL restricted — enable in AGC Debug/Release Profile)*
- `ohos.permission.WRITE_IMAGEVIDEO` *(ACL restricted — enable in AGC Debug/Release Profile)*
- `ohos.permission.MEDIA_LOCATION` *(optional — preserves original EXIF GPS metadata on upload)*

## 100% Pure GitHub Actions CI Setup (Zero Third-Party Dependencies)

Following Huawei's official [Obtaining Command Line Tools](https://developer.huawei.com/consumer/en/doc/harmonyos-guides/ide-commandline-get) and pipeline setup guide, the workflow pulls your own copy of the official Huawei Linux Command Line Tools from a **private GitHub repository Release** (no third-party cloud storage, no third-party SDK Actions, and avoids GHCR's 500 MB private package limit via GitHub Release's 2 GB per-asset quota + 10 GB `actions/cache`):

### Step 1 — Upload Official Command Line Tools to Your Private Repo Release

1. Download **Command Line Tools for HarmonyOS (Linux x86-64)** (`commandline-tools-linux-x64-*.zip`) from [Huawei Download Center](https://developer.huawei.com/consumer/cn/download/command-line-tools-for-hmos) and verify its official SHA-256.
2. Upload it to a Release in your own private repository (e.g. `<your-username>/harmonyos-clt-private`).
   - If the zip is **under 2 GB**, you can upload the `.zip` (and optional `clt.sha256`) directly.
   - If the zip is **over 2 GB**, split it into `< 2 GB` parts first:
     ```bash
     sha256sum commandline-tools-linux-x64-*.zip > clt.sha256
     split -b 1500m commandline-tools-linux-x64-*.zip clt-linux.zip.
     gh release create v26.0.0 clt-linux.zip.* clt.sha256 \
       -R <your-username>/harmonyos-clt-private \
       --title "Huawei Official Command Line Tools"
     ```
3. Create a Fine-grained GitHub PAT with **only `Contents: Read-only`** access to your private CLT repo, then configure in this repo's **Settings → Secrets and variables → Actions**:
   - **Variables**:
     - `HARMONY_SDK_TAG` = `v26.0.0` *(matching the Release tag you created)*
   - **Secrets**:
     - `HARMONY_SDK_REPO` = `<your-username>/harmonyos-clt-private` *(kept secret so private repo name never appears in public CI logs)*
     - `HARMONY_SDK_TOKEN` = the read-only PAT

### Step 2 — Local Signing & Real-Device Installation

Because Huawei AGC Debug / personal Release provisioning profiles (`.p7b`) and certificates (`.cer`) embed developer identity and registered device UDIDs, public GitHub Releases only publish the **unsigned** Release HAP (`immich-mesh-sync-harmonyos-unsigned.hap`).

To install on your own HarmonyOS 5/6/7 device, either open [`clients/harmonyos`](.) in **DevEco Studio** and sign with your own AGC Profile (ensure `bundleName` matches your AGC app and `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` ACL permissions are enabled), or sign the downloaded unsigned HAP locally with Huawei's official `hap-sign-tool.jar`:

```bash
java -jar hap-sign-tool.jar sign-app \
  -keyAlias "<your-key-alias>" \
  -signAlg SHA256withECDSA \
  -mode localSign \
  -appCertFile release.cer \
  -profileFile release.p7b \
  -inFile immich-mesh-sync-harmonyos-unsigned.hap \
  -keystoreFile release.p12 \
  -outFile immich-mesh-sync-harmonyos-signed.hap \
  -keyPwd "<your-key-password>" \
  -keystorePwd "<your-keystore-password>" \
  -signCode 1

hdc install -r immich-mesh-sync-harmonyos-signed.hap
```
