import Foundation
import UIKit
import Security

struct SyncSettings: Equatable {
    var serverUrl: String = "http://192.168.1.100:8090"
    var syncToken: String = ""
    var deviceId: String = ""
    var deviceName: String = UIDevice.current.name
    var hashConcurrency: Int = 6
    var smallUploadConcurrency: Int = 6
    var largeUploadConcurrency: Int = 2
    var downloadConcurrency: Int = 8
    var largeFileThresholdMb: Int = 50
    var pullBatchSize: Int = 100
    var maxRetries: Int = 3
    var patchExifForNonExifJpeg: Bool = true
    var keepScreenOn: Bool = true
    var defaultUnassignedAlbum: String = "Camera"
    var syncAlbumsOnUpload: Bool = true

    var largeFileThresholdBytes: Int64 {
        Int64(largeFileThresholdMb) * 1024 * 1024
    }

    var maxNetworkConcurrency: Int {
        max(smallUploadConcurrency + largeUploadConcurrency, max(downloadConcurrency, 8))
    }
}

final class SettingsStore {
    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    private var tokenQuery: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Bundle.main.bundleIdentifier ?? "ImmichMeshSync",
            kSecAttrAccount as String: "ims.sync_token"
        ]
    }

    private func storeToken(_ token: String) -> Bool {
        let query = tokenQuery
        if token.isEmpty {
            let status = SecItemDelete(query as CFDictionary)
            return status == errSecSuccess || status == errSecItemNotFound
        }
        let attributes: [String: Any] = [
            kSecValueData as String: Data(token.utf8),
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            let item = query.merging(attributes) { _, new in new }
            return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
        }
        return status == errSecSuccess
    }

    private func loadToken() -> String {
        var query = tokenQuery
        query[kSecReturnData as String] = true
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecSuccess, let data = result as? Data {
            defaults.removeObject(forKey: "ims.sync_token")
            return String(data: data, encoding: .utf8) ?? ""
        }
        guard status == errSecItemNotFound, let old = defaults.string(forKey: "ims.sync_token") else { return "" }
        if storeToken(old) { defaults.removeObject(forKey: "ims.sync_token") }
        return old
    }

    func load() -> SyncSettings {
        let deviceId: String
        if let existing = defaults.string(forKey: "ims.device_id"), !existing.isEmpty {
            deviceId = existing
        } else {
            let generated = "ios-\(UUID().uuidString.prefix(8).lowercased())"
            defaults.set(generated, forKey: "ims.device_id")
            deviceId = generated
        }

        let hasSaved = defaults.bool(forKey: "ims.initialized")
        if !hasSaved {
            var initial = SyncSettings()
            initial.deviceId = deviceId
            save(initial)
            return initial
        }

        return SyncSettings(
            serverUrl: defaults.string(forKey: "ims.server_url") ?? "http://192.168.1.100:8090",
            syncToken: loadToken(),
            deviceId: deviceId,
            deviceName: defaults.string(forKey: "ims.device_name") ?? UIDevice.current.name,
            hashConcurrency: clamp(defaults.integer(forKey: "ims.hash_concurrency"), 2, 12, fallback: 6),
            smallUploadConcurrency: clamp(defaults.integer(forKey: "ims.small_upload_concurrency"), 2, 16, fallback: 6),
            largeUploadConcurrency: clamp(defaults.integer(forKey: "ims.large_upload_concurrency"), 1, 4, fallback: 2),
            downloadConcurrency: clamp(defaults.integer(forKey: "ims.download_concurrency"), 2, 16, fallback: 8),
            largeFileThresholdMb: clamp(defaults.integer(forKey: "ims.large_file_threshold_mb"), 10, 500, fallback: 50),
            pullBatchSize: clamp(defaults.integer(forKey: "ims.pull_batch_size"), 20, 500, fallback: 100),
            maxRetries: clamp(defaults.integer(forKey: "ims.max_retries"), 0, 5, fallback: 3),
            patchExifForNonExifJpeg: defaults.object(forKey: "ims.patch_exif") as? Bool ?? true,
            keepScreenOn: defaults.object(forKey: "ims.keep_screen_on") as? Bool ?? true,
            defaultUnassignedAlbum: defaults.string(forKey: "ims.default_unassigned_album") ?? "Camera",
            syncAlbumsOnUpload: defaults.object(forKey: "ims.sync_albums_on_upload") as? Bool ?? true
        )
    }

    @discardableResult
    func save(_ s: SyncSettings) -> Bool {
        guard storeToken(s.syncToken.trimmingCharacters(in: .whitespacesAndNewlines)) else { return false }
        defaults.removeObject(forKey: "ims.sync_token")
        defaults.set(true, forKey: "ims.initialized")
        defaults.set(s.serverUrl.trimmingCharacters(in: .whitespacesAndNewlines), forKey: "ims.server_url")
        defaults.set(s.deviceId, forKey: "ims.device_id")
        defaults.set(s.deviceName.trimmingCharacters(in: .whitespacesAndNewlines), forKey: "ims.device_name")
        defaults.set(min(max(s.hashConcurrency, 2), 12), forKey: "ims.hash_concurrency")
        defaults.set(min(max(s.smallUploadConcurrency, 2), 16), forKey: "ims.small_upload_concurrency")
        defaults.set(min(max(s.largeUploadConcurrency, 1), 4), forKey: "ims.large_upload_concurrency")
        defaults.set(min(max(s.downloadConcurrency, 2), 16), forKey: "ims.download_concurrency")
        defaults.set(min(max(s.largeFileThresholdMb, 10), 500), forKey: "ims.large_file_threshold_mb")
        defaults.set(min(max(s.pullBatchSize, 20), 500), forKey: "ims.pull_batch_size")
        defaults.set(min(max(s.maxRetries, 0), 5), forKey: "ims.max_retries")
        defaults.set(s.patchExifForNonExifJpeg, forKey: "ims.patch_exif")
        defaults.set(s.keepScreenOn, forKey: "ims.keep_screen_on")
        let cleanAlbum = s.defaultUnassignedAlbum.trimmingCharacters(in: .whitespacesAndNewlines)
        defaults.set(cleanAlbum.isEmpty ? "Camera" : cleanAlbum, forKey: "ims.default_unassigned_album")
        defaults.set(s.syncAlbumsOnUpload, forKey: "ims.sync_albums_on_upload")
        return true
    }

    private func clamp(_ value: Int, _ lo: Int, _ hi: Int, fallback: Int) -> Int {
        if value == 0 && lo > 0 { return fallback }
        return min(max(value, lo), hi)
    }
}
