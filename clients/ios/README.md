# iOS Native Client (`clients/ios`, M3b)

Native **iOS 16+** client built with pure **Swift + SwiftUI + PhotoKit + CryptoKit + ImageIO + libz** (zero third-party runtime dependencies), implementing the full [`docs/protocol.md`](../../docs/protocol.md) `v1` coordinator sync protocol with feature parity alongside Android and HarmonyOS.

## Features

- **4-Tab Native SwiftUI Interface** (`同步` / `预览` / `日志` / `设置`):
  - **同步 (Sync)**: PhotoKit permission banner, real-time progress bar + throughput speed, Uploaded / Linked / Pulled / Archived counters, Pause / Resume / Safe Stop controls, Coordinator health check & Immich cloud index bootstrap.
  - **预览 (Visual Preview)**: 100% read-only dry-run scan → **「本机已删 · 待留存」** visual thumbnail card + circuit-breaker alert + 3-column detail grid, local upload album cards, cloud pull album cards with checkboxes, 3-column infinite-scrolling thumbnail grids (`order=DESC`), and full-screen lightbox.
  - **日志 (Logs)**: Real-time monospace log console with auto-scroll, copy-all, and clear controls.
  - **设置 (Settings)**: Coordinator URL, `SYNC_TOKEN`, device name, concurrency steppers, lossless EXIF patching toggle, upload album sync toggle, and screen wake-lock toggle.
- **Native `PhotoKit` & `ImageIO` Engine**:
  - Lightweight `PHAsset` scanning with persistent local metadata cache (`Caches/ims_local_meta_cache.json`) for fast repeat scans on 50k–100k+ libraries (automatically skips uncached iCloud-only placeholders).
  - Streaming O(1)-memory SHA-1 (`CryptoKit` `Insecure.SHA1`) and disk-staged multipart uploads for multi-GB 4K videos.
  - Magic-byte format sniffing to repair disguised extensions (e.g. QQ/WeChat JPEGs saved as `.png`) and lossless `CGImageDestinationCopyImageSource` EXIF `DateTimeOriginal` / `OffsetTimeOriginal` patching (zero pixel re-encoding, full timezone preservation).
  - Strict ascending `PHAssetCreationRequest` insertion with exact `creationDate` + automatic creation and batched organization of iOS user albums (`PHAssetCollection`).

## Installation

### Option A — Sideload Prebuilt IPA from GitHub Actions / Releases (No Mac Required)
GitHub Actions ([`.github/workflows/ios-build.yml`](../../.github/workflows/ios-build.yml)) automatically builds `immich-mesh-sync-ios-unsigned.ipa` on Apple Silicon `macos-26` (Xcode 26).

Install on your iPhone / iPad using any standard signing tool:
- **AltStore / SideStore**: Open `immich-mesh-sync-ios-unsigned.ipa` in AltStore/SideStore to sign with your free Apple ID.
- **Sideloadly**: Drag `immich-mesh-sync-ios-unsigned.ipa` into Sideloadly and sign onto your device over USB/Wi-Fi.
- **TrollStore / Developer Certificate**: Install directly or re-sign with your Apple Developer certificate.

### Option B — Build Locally with Xcode
Requires macOS with Xcode 16+ (or Xcode 26) and [XcodeGen](https://github.com/yonaskolb/XcodeGen):

```bash
cd clients/ios
brew install xcodegen
xcodegen generate
open ImmichMeshSync.xcodeproj
```

Select your Apple Development Team under **Signing & Capabilities**, connect your iPhone, and click **Run**.
