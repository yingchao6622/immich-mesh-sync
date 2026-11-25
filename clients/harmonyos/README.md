# HarmonyOS 7 Native Thin Shell (`clients/harmonyos`, M3)

Planned foreground ArkTS + ArkUI + `@kit.MediaLibraryKit` (`PhotoAccessHelper`) thin shell following [`docs/protocol.md`](../../docs/protocol.md):
- Paginated `PhotoAccessHelper` metadata scan with personal debug signing & restricted `READ_IMAGEVIDEO` / `WRITE_IMAGEVIDEO` ACL permissions.
- Direct `fd` streaming SHA-1 & upload for large 4K videos.
- Ascending serial write-back with real-device EXIF verification (`?patch_exif=true` supported on coordinator).
