import CryptoKit
import Foundation
import ImageIO
import Photos
import UIKit
import UniformTypeIdentifiers

struct LocalMediaItem: Identifiable, Hashable {
    let isLive: Bool
    let localId: String
    let displayName: String
    let mimeType: String
    let mediaType: String // "IMAGE" | "VIDEO"
    let fileSize: Int64
    let modifiedAtSeconds: Int64
    let takenAtSeconds: Int64
    let albumName: String?

    var id: String { localId }
}

struct PreparedPullFile {
    let fileURL: URL
    let filename: String
    let mimeType: String
    let sha1Hex: String
    let fileSize: Int64
    let exifPatched: Bool
    let extOrExifRepaired: Bool
    let extraTempURLToDelete: URL?
    var pairedVideo: URL? = nil
}

struct InsertedAssetResult {
    let localId: String
    let actualModifiedAtSeconds: Int64
}

private enum SniffedImageFormat {
    case jpeg
    case png
    case webp
    case heic

    var preferredExt: String {
        switch self {
        case .jpeg: return ".jpg"
        case .png: return ".png"
        case .webp: return ".webp"
        case .heic: return ".heic"
        }
    }

    var validExts: Set<String> {
        switch self {
        case .jpeg: return [".jpg", ".jpeg", ".jpe"]
        case .png: return [".png"]
        case .webp: return [".webp"]
        case .heic: return [".heic", ".heif"]
        }
    }

    var mimeType: String {
        switch self {
        case .jpeg: return "image/jpeg"
        case .png: return "image/png"
        case .webp: return "image/webp"
        case .heic: return "image/heic"
        }
    }
}

private struct CachedAssetMeta: Codable {
    let modifiedAt: Int64
    let fileSize: Int64
    let displayName: String
    let mimeType: String
    let locallyAvailable: Bool
}

enum GalleryRepositoryError: LocalizedError {
    case permissionDenied
    case assetNotFound(String)
    case resourceUnavailable(String)
    case insertFailed(String)

    var errorDescription: String? {
        switch self {
        case .permissionDenied:
            return "尚未授予相册读写权限，请先在设置中允许访问「所有照片」"
        case .assetNotFound(let id):
            return "本机相册中找不到资产：\(id)"
        case .resourceUnavailable(let id):
            return "资产仅保存在 iCloud 或无法读取本地文件：\(id)"
        case .insertFailed(let msg):
            return "写入 iOS 相册失败：\(msg)"
        }
    }
}

final class GalleryRepository {
    private let metaCacheURL: URL

    init() {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        self.metaCacheURL = caches.appendingPathComponent("ims_local_meta_cache.json")
    }

    func authorizationStatus() -> PHAuthorizationStatus {
        PHPhotoLibrary.authorizationStatus(for: .readWrite)
    }

    func hasFullPhotoAccess() -> Bool {
        let status = authorizationStatus()
        return status == .authorized || status == .limited
    }

    func requestAuthorization() async -> PHAuthorizationStatus {
        await PHPhotoLibrary.requestAuthorization(for: .readWrite)
    }

    func availableStorageBytes() -> Int64 {
        let homeURL = URL(fileURLWithPath: NSHomeDirectory())
        if let vals = try? homeURL.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]),
           let important = vals.volumeAvailableCapacityForImportantUsage,
           important > 0 {
            return important
        }
        if let vals = try? homeURL.resourceValues(forKeys: [.volumeAvailableCapacityKey]),
           let cap = vals.volumeAvailableCapacity {
            return Int64(cap)
        }
        return 0
    }

    // MARK: - Lightweight Gallery Scan (with Disk Meta Cache for 50k–100k+ Galleries)

    func scanAllMedia() throws -> ([LocalMediaItem], Bool) {
        let fullAccess = authorizationStatus() == .authorized
        guard hasFullPhotoAccess() else {
            throw GalleryRepositoryError.permissionDenied
        }

        // 1. Build localId -> user album title map (preserving user albums on upload)
        var albumByLocalId: [String: String] = [:]
        let albumFetch = PHAssetCollection.fetchAssetCollections(with: .album, subtype: .albumRegular, options: nil)
        albumFetch.enumerateObjects { collection, _, _ in
            guard let title = collection.localizedTitle?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !title.isEmpty else { return }
            let assetsInAlbum = PHAsset.fetchAssets(in: collection, options: nil)
            assetsInAlbum.enumerateObjects { asset, _, _ in
                if albumByLocalId[asset.localIdentifier] == nil {
                    albumByLocalId[asset.localIdentifier] = title
                }
            }
        }

        // 2. Load previous metadata cache to avoid repeated PHAssetResource queries on unchanged items
        var oldCache: [String: CachedAssetMeta] = [:]
        if let cacheData = try? Data(contentsOf: metaCacheURL),
           let decoded = try? JSONDecoder().decode([String: CachedAssetMeta].self, from: cacheData) {
            oldCache = decoded
        }
        var newCache: [String: CachedAssetMeta] = [:]
        newCache.reserveCapacity(max(1024, oldCache.count))

        let fetchOptions = PHFetchOptions()
        fetchOptions.predicate = NSPredicate(
            format: "mediaType == %d || mediaType == %d",
            PHAssetMediaType.image.rawValue,
            PHAssetMediaType.video.rawValue
        )
        let allAssets = PHAsset.fetchAssets(with: fetchOptions)

        var results: [LocalMediaItem] = []
        results.reserveCapacity(allAssets.count)

        for idx in 0..<allAssets.count {
            autoreleasepool {
                let asset = allAssets.object(at: idx)
                let localId = asset.localIdentifier
                let isVideo = asset.mediaType == .video
                let mediaType = isVideo ? "VIDEO" : "IMAGE"
                let takenSec = Int64((asset.creationDate ?? asset.modificationDate ?? Date()).timeIntervalSince1970)
                let modSec = Int64((asset.modificationDate ?? asset.creationDate ?? Date()).timeIntervalSince1970)

                if let cached = oldCache[localId], cached.modifiedAt == modSec, cached.locallyAvailable, cached.fileSize > 0 {
                    newCache[localId] = cached
                    guard cached.locallyAvailable, cached.fileSize > 0 else { return }
                    results.append(
                        LocalMediaItem(
                            isLive: asset.mediaSubtypes.contains(.photoLive),
                            localId: localId,
                            displayName: cached.displayName,
                            mimeType: cached.mimeType,
                            mediaType: mediaType,
                            fileSize: cached.fileSize,
                            modifiedAtSeconds: modSec,
                            takenAtSeconds: takenSec,
                            albumName: albumByLocalId[localId]
                        )
                    )
                    return
                }

                guard let primary = Self.primaryResource(for: asset) else { return }
                let locallyAvailable = (primary.value(forKey: "locallyAvailable") as? Bool) ?? true
                let fileSize = (primary.value(forKey: "fileSize") as? Int64) ?? 0
                let filename = primary.originalFilename.isEmpty
                    ? (isVideo ? "\(localId.prefix(8)).mov" : "\(localId.prefix(8)).jpg")
                    : primary.originalFilename
                let mimeType = Self.mimeType(forUTI: primary.uniformTypeIdentifier, isVideo: isVideo)

                let meta = CachedAssetMeta(
                    modifiedAt: modSec,
                    fileSize: fileSize,
                    displayName: filename,
                    mimeType: mimeType,
                    locallyAvailable: locallyAvailable
                )
                newCache[localId] = meta

                guard locallyAvailable, fileSize > 0 else { return }
                results.append(
                    LocalMediaItem(
                            isLive: asset.mediaSubtypes.contains(.photoLive),
                        localId: localId,
                        displayName: filename,
                        mimeType: mimeType,
                        mediaType: mediaType,
                        fileSize: fileSize,
                        modifiedAtSeconds: modSec,
                        takenAtSeconds: takenSec,
                        albumName: albumByLocalId[localId]
                    )
                )
            }
        }

        if let encoded = try? JSONEncoder().encode(newCache) {
            try? encoded.write(to: metaCacheURL, options: .atomic)
        }
        // A cloud-only or unreadable asset must never become evidence of deletion.
        return (results, fullAccess && authorizationStatus() == .authorized &&
                results.count == allAssets.count && !results.isEmpty)
    }

    // MARK: - Streaming O(1)-Memory SHA-1 & Temp Export for Upload

    func computeSha1Hex(for localId: String) async throws -> String {
        let resource = try fetchPrimaryResource(localId: localId)
        return try await withCheckedThrowingContinuation { cont in
            let opts = PHAssetResourceRequestOptions()
            opts.isNetworkAccessAllowed = false

            var hasher = Insecure.SHA1()
            var resumed = false

            PHAssetResourceManager.default().requestData(for: resource, options: opts) { chunk in
                hasher.update(data: chunk)
            } completionHandler: { error in
                guard !resumed else { return }
                resumed = true
                if let error {
                    cont.resume(throwing: error)
                } else {
                    let digest = hasher.finalize()
                    let hex = digest.map { String(format: "%02x", $0) }.joined()
                    cont.resume(returning: hex)
                }
            }
        }
    }

    func exportAssetToTempFile(localId: String, filename: String) async throws -> URL {
        let resource = try fetchPrimaryResource(localId: localId)
        return try await export(resource, filename: filename)
    }

    func exportCompanion(_ localId: String) async throws -> URL {
        guard let asset = PHAsset.fetchAssets(withLocalIdentifiers: [localId], options: nil).firstObject,
              let video = PHAssetResource.assetResources(for: asset).first(where: { $0.type == .pairedVideo }) else {
            throw GalleryRepositoryError.resourceUnavailable(localId)
        }
        return try await export(video, filename: video.originalFilename)
    }

    private func export(_ resource: PHAssetResource, filename: String) async throws -> URL {
        let cleanExt = URL(fileURLWithPath: filename).pathExtension
        let extSuffix = cleanExt.isEmpty ? "" : ".\(cleanExt)"
        let tempURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("ims_exp_\(UUID().uuidString)\(extSuffix)")
        try? FileManager.default.removeItem(at: tempURL)

        return try await withCheckedThrowingContinuation { cont in
            let opts = PHAssetResourceRequestOptions()
            opts.isNetworkAccessAllowed = false

            PHAssetResourceManager.default().writeData(for: resource, toFile: tempURL, options: opts) { error in
                if let error {
                    try? FileManager.default.removeItem(at: tempURL)
                    cont.resume(throwing: error)
                } else {
                    cont.resume(returning: tempURL)
                }
            }
        }
    }

    private func fetchPrimaryResource(localId: String) throws -> PHAssetResource {
        let fetch = PHAsset.fetchAssets(withLocalIdentifiers: [localId], options: nil)
        guard let asset = fetch.firstObject else {
            throw GalleryRepositoryError.assetNotFound(localId)
        }
        guard let resource = Self.primaryResource(for: asset) else {
            throw GalleryRepositoryError.resourceUnavailable(localId)
        }
        return resource
    }

    private static func primaryResource(for asset: PHAsset) -> PHAssetResource? {
        let resources = PHAssetResource.assetResources(for: asset)
        if asset.mediaType == .video {
            return resources.first(where: { $0.type == .video }) ?? resources.first
        }
        return resources.first(where: { $0.type == .photo })
            ?? resources.first(where: { $0.type == .fullSizePhoto })
            ?? resources.first
    }

    private static func mimeType(forUTI utiString: String, isVideo: Bool) -> String {
        if let ut = UTType(utiString), let mime = ut.preferredMIMEType {
            return mime
        }
        return isVideo ? "video/mp4" : "image/jpeg"
    }

    // MARK: - Pre-Insert Magic-Byte Guard + Lossless ImageIO EXIF DateTimeOriginal Repair

    func preparePulledImageIfNeeded(
        item: PullAssetItemDto,
        downloadedURL: URL,
        downloadedSha1: String,
        downloadedSize: Int64,
        alreadyExifPatched: Bool,
        patchExif: Bool,
        fetchServerPreview: () async -> Data?
    ) async -> PreparedPullFile {
        if item.mediaType.caseInsensitiveCompare("VIDEO") == .orderedSame {
            return PreparedPullFile(
                fileURL: downloadedURL,
                filename: item.originalFilename,
                mimeType: item.mimeType,
                sha1Hex: downloadedSha1,
                fileSize: downloadedSize,
                exifPatched: alreadyExifPatched,
                extOrExifRepaired: false,
                extraTempURLToDelete: nil
            )
        }

        let sniffed = Self.sniffImageFormat(at: downloadedURL)
        let lowerExt = Self.lowerExtension(of: item.originalFilename)

        var finalURL = downloadedURL
        var finalFilename = item.originalFilename
        var finalMime = item.mimeType
        var finalSha1 = downloadedSha1
        var finalSize = downloadedSize
        var finalPatched = alreadyExifPatched
        var repaired = false
        var extraTempURL: URL? = nil

        // 1. Repair disguised extensions (e.g. QQ/WeChat JPEG saved as .png) so PhotoKit accepts it cleanly
        if let sniffed {
            if !sniffed.validExts.contains(lowerExt) {
                finalFilename = Self.replaceExtension(of: item.originalFilename, with: sniffed.preferredExt)
                finalMime = sniffed.mimeType
                repaired = true
            } else if finalMime.isEmpty || finalMime.caseInsensitiveCompare("application/octet-stream") == .orderedSame {
                finalMime = sniffed.mimeType
            }
        }

        // 2. Verify iOS ImageIO can recognize the image; if completely undecodable, rescue via Immich preview -> 95% JPG
        let isRecognizedByImageIO: Bool = {
            guard let src = CGImageSourceCreateWithURL(finalURL as CFURL, nil) else { return false }
            return CGImageSourceGetCount(src) > 0
        }()

        if !isRecognizedByImageIO {
            if let previewData = await fetchServerPreview(),
               let uiImage = UIImage(data: previewData),
               let jpgData = uiImage.jpegData(compressionQuality: 0.95) {
                let rescuedURL = downloadedURL.deletingLastPathComponent()
                    .appendingPathComponent("\(item.immichAssetId)_rescued.jpg")
                do {
                    try jpgData.write(to: rescuedURL, options: .atomic)
                    if item.canonicalTakenAt > 0 {
                        let patchedURL = downloadedURL.deletingLastPathComponent()
                            .appendingPathComponent("\(item.immichAssetId)_rescued_exif.jpg")
                        if Self.losslessPatchJpegExif(
                            sourceURL: rescuedURL,
                            destURL: patchedURL,
                            canonicalTakenAt: item.canonicalTakenAt,
                            tzOffsetSeconds: item.tzOffsetSeconds
                        ) {
                            try? FileManager.default.removeItem(at: rescuedURL)
                            try FileManager.default.moveItem(at: patchedURL, to: rescuedURL)
                        }
                    }
                    let newSha1 = try CoordinatorApi.computeFileSha1Hex(at: rescuedURL)
                    let newSize = ((try? FileManager.default.attributesOfItem(atPath: rescuedURL.path)[.size]) as? NSNumber)?.int64Value ?? Int64(jpgData.count)
                    return PreparedPullFile(
                        fileURL: rescuedURL,
                        filename: Self.replaceExtension(of: item.originalFilename, with: ".jpg"),
                        mimeType: "image/jpeg",
                        sha1Hex: newSha1,
                        fileSize: newSize,
                        exifPatched: true,
                        extOrExifRepaired: true,
                        extraTempURLToDelete: rescuedURL
                    )
                } catch {
                    try? FileManager.default.removeItem(at: rescuedURL)
                }
            }
        }

        // 3. Lossless EXIF DateTimeOriginal patch for bare / stub-EXIF JPEGs via CGImageDestinationCopyImageSource
        if patchExif && sniffed == .jpeg && item.canonicalTakenAt > 0 {
            if Self.jpegLacksDateTimeOriginal(at: finalURL) {
                let patchedURL = downloadedURL.deletingLastPathComponent()
                    .appendingPathComponent("\(item.immichAssetId)_exif.jpg")
                if Self.losslessPatchJpegExif(
                    sourceURL: finalURL,
                    destURL: patchedURL,
                    canonicalTakenAt: item.canonicalTakenAt,
                    tzOffsetSeconds: item.tzOffsetSeconds
                ) {
                    if let newSha1 = try? CoordinatorApi.computeFileSha1Hex(at: patchedURL),
                       let attrs = try? FileManager.default.attributesOfItem(atPath: patchedURL.path),
                       let newSize = (attrs[.size] as? NSNumber)?.int64Value, newSize > 0 {
                        finalURL = patchedURL
                        finalSha1 = newSha1
                        finalSize = newSize
                        finalPatched = true
                        repaired = true
                        extraTempURL = patchedURL
                    } else {
                        try? FileManager.default.removeItem(at: patchedURL)
                    }
                }
            }
        }

        // Ensure temp file on disk has matching extension for PHAssetCreationRequest
        let desiredExt = URL(fileURLWithPath: finalFilename).pathExtension
        if !desiredExt.isEmpty && finalURL.pathExtension.lowercased() != desiredExt.lowercased() {
            let renamedURL = finalURL.deletingLastPathComponent()
                .appendingPathComponent("\(item.immichAssetId)_ready.\(desiredExt)")
            try? FileManager.default.removeItem(at: renamedURL)
            if (try? FileManager.default.copyItem(at: finalURL, to: renamedURL)) != nil {
                if let oldExtra = extraTempURL {
                    try? FileManager.default.removeItem(at: oldExtra)
                }
                finalURL = renamedURL
                extraTempURL = renamedURL
            }
        }

        return PreparedPullFile(
            fileURL: finalURL,
            filename: finalFilename,
            mimeType: finalMime,
            sha1Hex: finalSha1,
            fileSize: finalSize,
            exifPatched: finalPatched,
            extOrExifRepaired: repaired,
            extraTempURLToDelete: extraTempURL
        )
    }

    // MARK: - Strict Ascending PhotoKit Insert + Automatic Album Creation & Batch Organization

    func insertPulledAsset(
        item: PullAssetItemDto,
        prepared: PreparedPullFile
    ) async throws -> InsertedAssetResult {
        let isVideo = item.mediaType.caseInsensitiveCompare("VIDEO") == .orderedSame
        let takenSec = item.canonicalTakenAt > 0
            ? item.canonicalTakenAt
            : Int64(Date().timeIntervalSince1970)
        let creationDate = Date(timeIntervalSince1970: TimeInterval(takenSec))

        var createdLocalId: String?
        try await PHPhotoLibrary.shared().performChanges {
            let request = PHAssetCreationRequest.forAsset()
            request.creationDate = creationDate

            let resourceOptions = PHAssetResourceCreationOptions()
            resourceOptions.originalFilename = prepared.filename
            resourceOptions.shouldMoveFile = false

            let resourceType: PHAssetResourceType = isVideo ? .video : .photo
            request.addResource(with: resourceType, fileURL: prepared.fileURL, options: resourceOptions)
            if let video = prepared.pairedVideo {
                request.addResource(with: .pairedVideo, fileURL: video, options: nil)
            }
            createdLocalId = request.placeholderForCreatedAsset?.localIdentifier
        }

        guard let localId = createdLocalId, !localId.isEmpty else {
            throw GalleryRepositoryError.insertFailed("未返回新建资产 localIdentifier（\(prepared.filename)）")
        }

        // Fetch actual modificationDate stored by PhotoKit so next manifest matches without re-hashing
        let fetched = PHAsset.fetchAssets(withLocalIdentifiers: [localId], options: nil).firstObject
        if prepared.pairedVideo != nil && fetched?.mediaSubtypes.contains(.photoLive) != true {
            throw GalleryRepositoryError.insertFailed("系统未确认实况配对，请检查图库后再重试")
        }
        let actualModSec = Int64((fetched?.modificationDate ?? creationDate).timeIntervalSince1970)
        return InsertedAssetResult(localId: localId, actualModifiedAtSeconds: actualModSec)
    }

    /// Batches PhotoKit user-album organization for newly inserted assets, automatically creating
    /// non-camera albums when missing (camera-class albums stay in Library/Recents).
    func addAssetsToAlbumsBatch(
        entries: [(localId: String, albumName: String?)],
        defaultAlbumName: String
    ) async {
        var grouped: [String: [String]] = [:]
        for entry in entries {
            guard let target = Self.resolveTargetAlbumTitle(
                cloudAlbum: entry.albumName,
                defaultAlbumName: defaultAlbumName
            ) else {
                continue
            }
            grouped[target, default: []].append(entry.localId)
        }
        guard !grouped.isEmpty else { return }

        // Index existing user albums case-insensitively
        var existingByLower: [String: PHAssetCollection] = [:]
        let allAlbums = PHAssetCollection.fetchAssetCollections(with: .album, subtype: .albumRegular, options: nil)
        allAlbums.enumerateObjects { col, _, _ in
            if let title = col.localizedTitle?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty {
                existingByLower[title.lowercased()] = col
            }
        }

        for (albumTitle, localIds) in grouped {
            let assetsFetch = PHAsset.fetchAssets(withLocalIdentifiers: localIds, options: nil)
            guard assetsFetch.count > 0 else { continue }

            let targetAlbum: PHAssetCollection?
            if let found = existingByLower[albumTitle.lowercased()] {
                targetAlbum = found
            } else {
                var newAlbumId: String?
                do {
                    try await PHPhotoLibrary.shared().performChanges {
                        let createReq = PHAssetCollectionChangeRequest.creationRequestForAssetCollection(withTitle: albumTitle)
                        newAlbumId = createReq.placeholderForCreatedAssetCollection.localIdentifier
                    }
                    if let newId = newAlbumId {
                        targetAlbum = PHAssetCollection.fetchAssetCollections(withLocalIdentifiers: [newId], options: nil).firstObject
                        if let col = targetAlbum {
                            existingByLower[albumTitle.lowercased()] = col
                        }
                    } else {
                        targetAlbum = nil
                    }
                } catch {
                    targetAlbum = nil
                }
            }

            guard let collection = targetAlbum else { continue }
            do {
                try await PHPhotoLibrary.shared().performChanges {
                    if let changeReq = PHAssetCollectionChangeRequest(for: collection) {
                        changeReq.addAssets(assetsFetch)
                    }
                }
            } catch {
                // Non-fatal: asset is already safely in the photo library
            }
        }
    }

    static func resolveTargetAlbumTitle(cloudAlbum: String?, defaultAlbumName: String) -> String? {
        let raw = cloudAlbum?.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidate = (raw?.isEmpty == false ? raw : defaultAlbumName.trimmingCharacters(in: .whitespacesAndNewlines))
        guard let title = candidate, !title.isEmpty else { return nil }
        let lower = title.lowercased()
        // Camera-class assets belong directly in Apple Photos Library / Recents without a redundant "Camera" folder
        if ["camera", "相机", "由我拍摄", "dcim", "recents", "最近项目"].contains(lower) {
            return nil
        }
        return title
    }

    // MARK: - Private ImageIO & Magic-Byte Helpers

    private static func sniffImageFormat(at url: URL) -> SniffedImageFormat? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        guard let header = try? handle.read(upToCount: 16), header.count >= 2 else { return nil }
        let bytes = [UInt8](header)

        if bytes[0] == 0xFF && bytes[1] == 0xD8 {
            return .jpeg
        }
        if bytes.count >= 8 &&
            bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4E && bytes[3] == 0x47 &&
            bytes[4] == 0x0D && bytes[5] == 0x0A && bytes[6] == 0x1A && bytes[7] == 0x0A {
            return .png
        }
        if bytes.count >= 12 {
            let tag0 = String(bytes: bytes[0..<4], encoding: .ascii)
            let boxType = String(bytes: bytes[4..<8], encoding: .ascii)
            let tag8 = String(bytes: bytes[8..<12], encoding: .ascii)
            if tag0 == "RIFF" && tag8 == "WEBP" {
                return .webp
            }
            if boxType == "ftyp", let brand = tag8?.lowercased(),
               ["heic", "heix", "hevc", "hevx", "mif1", "msf1"].contains(brand) {
                return .heic
            }
        }
        return nil
    }

    private static func lowerExtension(of filename: String) -> String {
        let ext = URL(fileURLWithPath: filename).pathExtension.lowercased()
        return ext.isEmpty ? "" : ".\(ext)"
    }

    private static func replaceExtension(of filename: String, with newExt: String) -> String {
        let url = URL(fileURLWithPath: filename)
        let stem = url.deletingPathExtension().lastPathComponent
        let cleanStem = stem.isEmpty ? filename : stem
        return "\(cleanStem)\(newExt)"
    }

    private static func jpegLacksDateTimeOriginal(at url: URL) -> Bool {
        guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
              let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any] else {
            return false
        }
        guard let exif = props[kCGImagePropertyExifDictionary] as? [CFString: Any],
              let dt = exif[kCGImagePropertyExifDateTimeOriginal] as? String else {
            return true
        }
        let trimmed = dt.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.count < 19 || trimmed.hasPrefix("0000:")
    }

    private static func formatWallClockExif(canonicalTakenAt: Int64, tzOffsetSeconds: Int) -> (String, String) {
        let effectiveTz = tzOffsetSeconds != 0
            ? tzOffsetSeconds
            : TimeZone.current.secondsFromGMT(for: Date(timeIntervalSince1970: TimeInterval(canonicalTakenAt)))
        let shiftedDate = Date(timeIntervalSince1970: TimeInterval(canonicalTakenAt + Int64(effectiveTz)))
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 0)!
        let comps = cal.dateComponents([.year, .month, .day, .hour, .minute, .second], from: shiftedDate)

        let dtStr = String(
            format: "%04d:%02d:%02d %02d:%02d:%02d",
            comps.year ?? 1970,
            comps.month ?? 1,
            comps.day ?? 1,
            comps.hour ?? 0,
            comps.minute ?? 0,
            comps.second ?? 0
        )
        let sign = effectiveTz >= 0 ? "+" : "-"
        let absSec = abs(effectiveTz)
        let offsetStr = String(format: "%@%02d:%02d", sign, absSec / 3600, (absSec % 3600) / 60)
        return (dtStr, offsetStr)
    }

    /// Losslessly injects DateTimeOriginal / OffsetTimeOriginal into a JPEG without re-encoding pixels.
    private static func losslessPatchJpegExif(
        sourceURL: URL,
        destURL: URL,
        canonicalTakenAt: Int64,
        tzOffsetSeconds: Int
    ) -> Bool {
        guard let src = CGImageSourceCreateWithURL(sourceURL as CFURL, nil),
              let uti = CGImageSourceGetType(src),
              let dst = CGImageDestinationCreateWithURL(destURL as CFURL, uti, 1, nil) else {
            return false
        }
        let (dtStr, offsetStr) = formatWallClockExif(
            canonicalTakenAt: canonicalTakenAt,
            tzOffsetSeconds: tzOffsetSeconds
        )
        let exifPatch: [CFString: Any] = [
            kCGImagePropertyExifDateTimeOriginal: dtStr,
            kCGImagePropertyExifDateTimeDigitized: dtStr,
            kCGImagePropertyExifOffsetTimeOriginal: offsetStr,
            kCGImagePropertyExifOffsetTimeDigitized: offsetStr,
            kCGImagePropertyExifOffsetTime: offsetStr,
        ]
        let tiffPatch: [CFString: Any] = [
            kCGImagePropertyTIFFDateTime: dtStr,
        ]
        let metadata: [CFString: Any] = [
            kCGImageDestinationMergeMetadata: true,
            kCGImagePropertyExifDictionary: exifPatch,
            kCGImagePropertyTIFFDictionary: tiffPatch,
        ]

        var cfError: Unmanaged<CFError>?
        let ok = CGImageDestinationCopyImageSource(dst, src, metadata as CFDictionary, &cfError)
        return ok
    }
}
