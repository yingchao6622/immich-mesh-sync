# iOS Native Thin Shell (`clients/ios`, M3)

Planned foreground SwiftUI + `PhotoKit` thin shell following [`docs/protocol.md`](../../docs/protocol.md):
- Lightweight `PHAsset.fetchAssets` projection (skipping iCloud-only uncached placeholders).
- Streaming SHA-1 & two-lane upload via `PHAssetResourceManager`.
- Ascending serial `PHAssetCreationRequest` insertion with explicit `creationDate` + 20ms pacing + `Sync-Recent`/target album organization.
