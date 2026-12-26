import Photos
import SwiftUI
import UIKit

/// Memory + disk cached thumbnail loader for both authenticated remote coordinator thumbnails
/// and local PhotoKit PHAssets.
final class ThumbnailLoader {
    private let api: CoordinatorApi
    private let memoryCache = NSCache<NSString, UIImage>()
    private let diskCacheDir: URL
    private let imageManager = PHCachingImageManager()
    private let trimQueue = DispatchQueue(label: "ims.thumb.trim", qos: .utility)
    private let trimLock = NSLock()
    private var writesSinceTrim = 0
    private var isTrimming = false
    private let maxDiskCacheBytes: Int64 = 512 * 1024 * 1024
    private let trimTargetDiskBytes: Int64 = 400 * 1024 * 1024

    init(api: CoordinatorApi) {
        self.api = api
        memoryCache.countLimit = 400
        memoryCache.totalCostLimit = 48 * 1024 * 1024

        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        self.diskCacheDir = caches.appendingPathComponent("ims_thumb_cache", isDirectory: true)
        try? FileManager.default.createDirectory(at: diskCacheDir, withIntermediateDirectories: true)
    }

    private func scheduleTrimIfNeeded() {
        var shouldTrim = false
        trimLock.lock()
        writesSinceTrim += 1
        if writesSinceTrim >= 25 && !isTrimming {
            writesSinceTrim = 0
            isTrimming = true
            shouldTrim = true
        }
        trimLock.unlock()
        guard shouldTrim else { return }

        let dir = diskCacheDir
        let maxBytes = maxDiskCacheBytes
        let targetBytes = trimTargetDiskBytes
        trimQueue.async { [weak self] in
            defer {
                if let self {
                    self.trimLock.lock()
                    self.isTrimming = false
                    self.trimLock.unlock()
                }
            }
            let fm = FileManager.default
            let keys: [URLResourceKey] = [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
            guard let urls = try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles]) else {
                return
            }
            var entries: [(url: URL, size: Int64, mtime: Date)] = []
            var total: Int64 = 0
            for url in urls {
                guard let vals = try? url.resourceValues(forKeys: Set(keys)),
                      vals.isRegularFile == true else { continue }
                let size = Int64(vals.fileSize ?? 0)
                let mtime = vals.contentModificationDate ?? .distantPast
                total += size
                entries.append((url, size, mtime))
            }
            guard total > maxBytes else { return }
            entries.sort { $0.mtime < $1.mtime }
            for entry in entries {
                if total <= targetBytes { break }
                if (try? fm.removeItem(at: entry.url)) != nil {
                    total -= entry.size
                }
            }
        }
    }

    func cachedRemote(assetId: String, size: String) -> UIImage? {
        memoryCache.object(forKey: "remote:\(size):\(assetId)" as NSString)
    }

    func loadRemote(assetId: String, size: String = "thumbnail") async -> UIImage? {
        let key = "remote:\(size):\(assetId)" as NSString
        if let hit = memoryCache.object(forKey: key) {
            return hit
        }

        let safeName = "\(size)_\(assetId.replacingOccurrences(of: "[^a-zA-Z0-9_-]", with: "_", options: .regularExpression)).bin"
        let diskURL = diskCacheDir.appendingPathComponent(safeName)

        let data: Data?
        if let diskData = try? Data(contentsOf: diskURL), !diskData.isEmpty {
            if let attrs = try? FileManager.default.attributesOfItem(atPath: diskURL.path),
               let mtime = attrs[.modificationDate] as? Date,
               Date().timeIntervalSince(mtime) > 60 {
                try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: diskURL.path)
            }
            data = diskData
        } else if let fetched = await api.fetchThumbnailBytes(assetId: assetId, size: size) {
            try? fetched.write(to: diskURL, options: .atomic)
            scheduleTrimIfNeeded()
            data = fetched
        } else {
            data = nil
        }

        guard let imgData = data, let image = UIImage(data: imgData) else {
            return nil
        }
        let cost = Int(image.size.width * image.size.height * image.scale * image.scale * 4)
        memoryCache.setObject(image, forKey: key, cost: max(1, cost))
        return image
    }

    func loadLocal(localIdentifier: String, targetPx: CGFloat = 360) async -> UIImage? {
        let key = "local:\(Int(targetPx)):\(localIdentifier)" as NSString
        if let hit = memoryCache.object(forKey: key) {
            return hit
        }

        let fetch = PHAsset.fetchAssets(withLocalIdentifiers: [localIdentifier], options: nil)
        guard let asset = fetch.firstObject else { return nil }

        let image: UIImage? = await withCheckedContinuation { cont in
            let opts = PHImageRequestOptions()
            opts.deliveryMode = .highQualityFormat
            opts.resizeMode = .fast
            opts.isNetworkAccessAllowed = false
            opts.isSynchronous = false

            var resumed = false
            imageManager.requestImage(
                for: asset,
                targetSize: CGSize(width: targetPx, height: targetPx),
                contentMode: .aspectFill,
                options: opts
            ) { img, info in
                let isDegraded = (info?[PHImageResultIsDegradedKey] as? Bool) ?? false
                if isDegraded && img != nil { return }
                guard !resumed else { return }
                resumed = true
                cont.resume(returning: img)
            }
        }

        if let image {
            let cost = Int(image.size.width * image.size.height * image.scale * image.scale * 4)
            memoryCache.setObject(image, forKey: key, cost: max(1, cost))
        }
        return image
    }
}

struct RemoteThumbnailView: View {
    let loader: ThumbnailLoader
    let assetId: String?
    var size: String = "thumbnail"
    var contentMode: ContentMode = .fill

    @State private var image: UIImage?
    @State private var failed = false

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .aspectRatio(contentMode: contentMode)
            } else {
                ZStack {
                    Color(.secondarySystemFill)
                    Image(systemName: failed ? "photo.badge.exclamationmark" : "photo")
                        .font(.title3)
                        .foregroundStyle(.secondary.opacity(0.6))
                }
            }
        }
        .task(id: "\(size):\(assetId ?? "")") {
            guard let assetId, !assetId.isEmpty else {
                image = nil
                failed = true
                return
            }
            if let cached = loader.cachedRemote(assetId: assetId, size: size) {
                image = cached
                failed = false
                return
            }
            failed = false
            let loaded = await loader.loadRemote(assetId: assetId, size: size)
            image = loaded
            failed = (loaded == nil)
        }
    }
}

struct LocalThumbnailView: View {
    let loader: ThumbnailLoader
    let localIdentifier: String?
    var targetPx: CGFloat = 360
    var contentMode: ContentMode = .fill

    @State private var image: UIImage?
    @State private var failed = false

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .aspectRatio(contentMode: contentMode)
            } else {
                ZStack {
                    Color(.secondarySystemFill)
                    Image(systemName: failed ? "photo.badge.exclamationmark" : "photo")
                        .font(.title3)
                        .foregroundStyle(.secondary.opacity(0.6))
                }
            }
        }
        .task(id: "\(Int(targetPx)):\(localIdentifier ?? "")") {
            guard let localIdentifier, !localIdentifier.isEmpty else {
                image = nil
                failed = true
                return
            }
            failed = false
            let loaded = await loader.loadLocal(localIdentifier: localIdentifier, targetPx: targetPx)
            image = loaded
            failed = (loaded == nil)
        }
    }
}
