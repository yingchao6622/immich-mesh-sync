import Foundation

// MARK: - Coordinator v1 Protocol DTOs

struct HealthResponse: Codable {
    let status: String
    let immichReachable: Bool
    let immichVersion: String?
    let immichUsesVisibilityApi: Bool
    let retentionAlbumId: String?
    let trackedAssets: Int64

    enum CodingKeys: String, CodingKey {
        case status
        case immichReachable = "immich_reachable"
        case immichVersion = "immich_version"
        case immichUsesVisibilityApi = "immich_uses_visibility_api"
        case retentionAlbumId = "retention_album_id"
        case trackedAssets = "tracked_assets"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status = try c.decode(String.self, forKey: .status)
        immichReachable = try c.decode(Bool.self, forKey: .immichReachable)
        immichVersion = try c.decodeIfPresent(String.self, forKey: .immichVersion)
        immichUsesVisibilityApi = try c.decodeIfPresent(Bool.self, forKey: .immichUsesVisibilityApi) ?? false
        retentionAlbumId = try c.decodeIfPresent(String.self, forKey: .retentionAlbumId)
        trackedAssets = try c.decodeIfPresent(Int64.self, forKey: .trackedAssets) ?? 0
    }
}

struct BootstrapResponse: Codable {
    let importedOrUpdated: Int
    let activeCount: Int
    let archivedCount: Int

    enum CodingKeys: String, CodingKey {
        case importedOrUpdated = "imported_or_updated"
        case activeCount = "active_count"
        case archivedCount = "archived_count"
    }
}

struct RegisterDeviceRequest: Codable {
    let deviceId: String
    let platform: String
    let deviceName: String

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case platform
        case deviceName = "device_name"
    }
}

struct RegisterDeviceResponse: Codable {
    let deviceId: String
    let platform: String
    let lastPullTakenAt: Int64
    let lastPullAssetId: String
    let recommendedSmallConcurrency: Int
    let recommendedLargeConcurrency: Int
    let largeFileThresholdBytes: Int64

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case platform
        case lastPullTakenAt = "last_pull_taken_at"
        case lastPullAssetId = "last_pull_asset_id"
        case recommendedSmallConcurrency = "recommended_small_concurrency"
        case recommendedLargeConcurrency = "recommended_large_concurrency"
        case largeFileThresholdBytes = "large_file_threshold_bytes"
    }
}

struct ManifestItemDto: Codable {
    let localId: String
    let fileSize: Int64
    let modifiedAt: Int64
    let takenAt: Int64

    enum CodingKeys: String, CodingKey {
        case localId = "local_id"
        case fileSize = "file_size"
        case modifiedAt = "modified_at"
        case takenAt = "taken_at"
    }
}

struct ManifestRequest: Codable {
    let scanComplete: Bool
    let deviceId: String
    let availableStorageBytes: Int64
    let items: [ManifestItemDto]

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case scanComplete = "scan_complete"
        case availableStorageBytes = "available_storage_bytes"
        case items
    }
}

struct DeletedCandidateDto: Codable, Identifiable, Hashable {
    let localId: String
    let immichAssetId: String
    let originalFilename: String
    let canonicalTakenAt: Int64

    var id: String { "\(localId):\(immichAssetId)" }

    enum CodingKeys: String, CodingKey {
        case localId = "local_id"
        case immichAssetId = "immich_asset_id"
        case originalFilename = "original_filename"
        case canonicalTakenAt = "canonical_taken_at"
    }
}

struct PendingLocalCleanupDto: Codable {
    let localId: String
    let immichAssetId: String
    let originalFilename: String

    enum CodingKeys: String, CodingKey {
        case localId = "local_id"
        case immichAssetId = "immich_asset_id"
        case originalFilename = "original_filename"
    }
}

struct PullAlbumSummaryDto: Codable, Identifiable, Hashable {
    let albumName: String?
    let missingCount: Int64
    let missingBytes: Int64
    let coverAssetId: String?

    var id: String { albumName ?? "__unassigned__" }

    enum CodingKeys: String, CodingKey {
        case albumName = "album_name"
        case missingCount = "missing_count"
        case missingBytes = "missing_bytes"
        case coverAssetId = "cover_asset_id"
    }
}

struct PullSummaryDto: Codable {
    let missingCount: Int64
    let missingTotalBytes: Int64
    let storageSufficient: Bool
    let albums: [PullAlbumSummaryDto]

    enum CodingKeys: String, CodingKey {
        case missingCount = "missing_count"
        case missingTotalBytes = "missing_total_bytes"
        case storageSufficient = "storage_sufficient"
        case albums
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        missingCount = try c.decode(Int64.self, forKey: .missingCount)
        missingTotalBytes = try c.decode(Int64.self, forKey: .missingTotalBytes)
        storageSufficient = try c.decode(Bool.self, forKey: .storageSufficient)
        albums = try c.decodeIfPresent([PullAlbumSummaryDto].self, forKey: .albums) ?? []
    }
}

struct ManifestResponse: Codable {
    let manifestId: String?
    let needHashLocalIds: [String]
    let deletedCandidates: [DeletedCandidateDto]
    let requiresDeleteConfirm: Bool
    let deleteConfirmReason: String?
    let pendingLocalCleanup: [PendingLocalCleanupDto]
    let pullSummary: PullSummaryDto
    let restoredFromRetentionCount: Int

    enum CodingKeys: String, CodingKey {
        case manifestId = "manifest_id"
        case needHashLocalIds = "need_hash_local_ids"
        case deletedCandidates = "deleted_candidates"
        case requiresDeleteConfirm = "requires_delete_confirm"
        case deleteConfirmReason = "delete_confirm_reason"
        case pendingLocalCleanup = "pending_local_cleanup"
        case pullSummary = "pull_summary"
        case restoredFromRetentionCount = "restored_from_retention_count"
    }
}

struct ConfirmDeletesRequest: Codable {
    let manifestId: String
    let deviceId: String
    let localIds: [String]

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case manifestId = "manifest_id"
        case localIds = "local_ids"
    }
}

struct ConfirmDeletesResponse: Codable {
    let archivedCount: Int
    let retentionAlbumId: String

    enum CodingKeys: String, CodingKey {
        case archivedCount = "archived_count"
        case retentionAlbumId = "retention_album_id"
    }
}

struct HashCheckItemDto: Codable {
    let localId: String
    let sha1: String
    let fileSize: Int64
    let modifiedAt: Int64

    enum CodingKeys: String, CodingKey {
        case localId = "local_id"
        case sha1
        case fileSize = "file_size"
        case modifiedAt = "modified_at"
    }
}

struct CheckHashesRequest: Codable {
    let deviceId: String
    let items: [HashCheckItemDto]

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case items
    }
}

struct CheckHashesResponse: Codable {
    let missingLocalIds: [String]

    enum CodingKeys: String, CodingKey {
        case missingLocalIds = "missing_local_ids"
    }
}

struct UploadResponse: Codable {
    let livePhotoVideoId: String?
    let immichAssetId: String
    let rawSha1: String
    let canonicalTakenAt: Int64
    let duplicate: Bool

    enum CodingKeys: String, CodingKey {
        case livePhotoVideoId = "live_photo_video_id"
        case immichAssetId = "immich_asset_id"
        case rawSha1 = "raw_sha1"
        case canonicalTakenAt = "canonical_taken_at"
        case duplicate
    }
}

struct PullAssetItemDto: Codable, Identifiable, Hashable {
    let livePhotoVideoId: String?
    let immichAssetId: String
    let rawSha1: String
    let mediaType: String
    let mimeType: String
    let originalFilename: String
    let fileSize: Int64
    let canonicalTakenAt: Int64
    let tzOffsetSeconds: Int
    let exifStatus: String
    let albumName: String?

    var id: String { immichAssetId }

    enum CodingKeys: String, CodingKey {
        case livePhotoVideoId = "live_photo_video_id"
        case immichAssetId = "immich_asset_id"
        case rawSha1 = "raw_sha1"
        case mediaType = "media_type"
        case mimeType = "mime_type"
        case originalFilename = "original_filename"
        case fileSize = "file_size"
        case canonicalTakenAt = "canonical_taken_at"
        case tzOffsetSeconds = "tz_offset_seconds"
        case exifStatus = "exif_status"
        case albumName = "album_name"
    }
}

struct PullBatchResponse: Codable {
    let items: [PullAssetItemDto]
    let nextCursorTakenAt: Int64
    let nextCursorAssetId: String
    let hasMore: Bool

    enum CodingKeys: String, CodingKey {
        case items
        case nextCursorTakenAt = "next_cursor_taken_at"
        case nextCursorAssetId = "next_cursor_asset_id"
        case hasMore = "has_more"
    }
}

struct AckPulledItemDto: Codable {
    let immichAssetId: String
    let localId: String
    let localSha1: String
    let fileSize: Int64
    let modifiedAt: Int64
    let exifPatched: Bool

    enum CodingKeys: String, CodingKey {
        case immichAssetId = "immich_asset_id"
        case localId = "local_id"
        case localSha1 = "local_sha1"
        case fileSize = "file_size"
        case modifiedAt = "modified_at"
        case exifPatched = "exif_patched"
    }
}

struct AckPulledRequest: Codable {
    let deviceId: String
    let items: [AckPulledItemDto]
    let cursorTakenAt: Int64?
    let cursorAssetId: String?

    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id"
        case items
        case cursorTakenAt = "cursor_taken_at"
        case cursorAssetId = "cursor_asset_id"
    }
}

struct AckPulledResponse: Codable {
    let acknowledged: Int
    let lastPullTakenAt: Int64
    let lastPullAssetId: String

    enum CodingKeys: String, CodingKey {
        case acknowledged
        case lastPullTakenAt = "last_pull_taken_at"
        case lastPullAssetId = "last_pull_asset_id"
    }
}

// MARK: - Formatting Helpers

enum Formatters {
    private static let dateTimeFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "yyyy-MM-dd HH:mm"
        f.locale = Locale(identifier: "en_US_POSIX")
        return f
    }()

    private static let logTimeFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        f.locale = Locale(identifier: "en_US_POSIX")
        return f
    }()

    static func formatBytes(_ bytes: Int64) -> String {
        if bytes <= 0 { return "0 B" }
        let units = ["B", "KB", "MB", "GB", "TB"]
        var value = Double(bytes)
        var idx = 0
        while value >= 1024.0 && idx < units.count - 1 {
            value /= 1024.0
            idx += 1
        }
        if idx == 0 {
            return "\(bytes) B"
        }
        return String(format: "%.1f %@", value, units[idx])
    }

    static func formatSpeed(_ bytesPerSec: Double) -> String {
        if bytesPerSec <= 1.0 { return "0 B/s" }
        return "\(formatBytes(Int64(bytesPerSec)))/s"
    }

    static func formatDateTime(_ epochSec: Int64) -> String {
        guard epochSec > 0 else { return "-" }
        return dateTimeFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(epochSec)))
    }

    static func nowLogTime() -> String {
        logTimeFormatter.string(from: Date())
    }
}
