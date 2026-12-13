import CryptoKit
import Foundation

struct DownloadedFileResult {
    let fileURL: URL
    let sha1Hex: String
    let fileSize: Int64
    let exifPatched: Bool
}

enum CoordinatorApiError: LocalizedError {
    case invalidURL(String)
    case httpError(Int, String)
    case integrityError(String)

    var errorDescription: String? {
        switch self {
        case .invalidURL(let url):
            return "无效的服务端地址：\(url)"
        case .httpError(let code, let body):
            let trimmed = body.prefix(240)
            return "HTTP \(code): \(trimmed)"
        case .integrityError(let msg):
            return msg
        }
    }
}

/// High-throughput Coordinator v1 HTTP client backed by URLSession Keep-Alive connection pool.
final class CoordinatorApi {
    private let baseURL: String
    private let token: String
    private let session: URLSession
    private let encoder = JSONEncoder()
    private let decoder = JSONDecoder()

    init(baseUrl: String, token: String, maxConcurrency: Int = 12) {
        self.baseURL = baseUrl
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        self.token = token.trimmingCharacters(in: .whitespacesAndNewlines)

        let config = URLSessionConfiguration.default
        config.httpMaximumConnectionsPerHost = max(16, maxConcurrency * 2)
        config.timeoutIntervalForRequest = 120
        config.timeoutIntervalForResource = 600
        config.waitsForConnectivity = false
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        self.session = URLSession(configuration: config)
    }

    deinit {
        session.finishTasksAndInvalidate()
    }

    private func makeRequest(path: String, method: String = "GET") throws -> URLRequest {
        let full = "\(baseURL)\(path)"
        guard let url = URL(string: full) else {
            throw CoordinatorApiError.invalidURL(full)
        }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return req
    }

    private func performJSON<Res: Decodable>(_ req: URLRequest) async throws -> Res {
        let (data, response) = try await session.data(for: req)
        guard let http = response as? HTTPURLResponse else {
            throw CoordinatorApiError.integrityError("非 HTTP 响应")
        }
        guard (200..<300).contains(http.statusCode) else {
            let text = String(data: data, encoding: .utf8) ?? ""
            throw CoordinatorApiError.httpError(http.statusCode, text)
        }
        return try decoder.decode(Res.self, from: data)
    }

    func healthCheck() async throws -> HealthResponse {
        let req = try makeRequest(path: "/api/v1/health", method: "GET")
        return try await performJSON(req)
    }

    func bootstrapImmich() async throws -> BootstrapResponse {
        var req = try makeRequest(path: "/api/v1/admin/bootstrap-immich", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.httpBody = Data("{}".utf8)
        return try await performJSON(req)
    }

    func registerDevice(_ payload: RegisterDeviceRequest) async throws -> RegisterDeviceResponse {
        var req = try makeRequest(path: "/api/v1/devices/register", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.httpBody = try encoder.encode(payload)
        return try await performJSON(req)
    }

    func submitManifestGzip(_ payload: ManifestRequest) async throws -> ManifestResponse {
        let raw = try encoder.encode(payload)
        var req = try makeRequest(path: "/api/v1/sync/manifest", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        if let gz = GzipHelper.compress(raw), !gz.isEmpty {
            req.setValue("gzip", forHTTPHeaderField: "Content-Encoding")
            req.httpBody = gz
        } else {
            req.httpBody = raw
        }
        return try await performJSON(req)
    }

    func confirmDeletes(manifestId: String, deviceId: String, localIds: [String]) async throws -> ConfirmDeletesResponse {
        var req = try makeRequest(path: "/api/v1/sync/confirm-deletes", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.httpBody = try encoder.encode(ConfirmDeletesRequest(manifestId: manifestId, deviceId: deviceId, localIds: localIds))
        return try await performJSON(req)
    }

    func checkHashes(deviceId: String, items: [HashCheckItemDto]) async throws -> CheckHashesResponse {
        var req = try makeRequest(path: "/api/v1/sync/check-hashes", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.httpBody = try encoder.encode(CheckHashesRequest(deviceId: deviceId, items: items))
        return try await performJSON(req)
    }

    /// Streams a local file as multipart/form-data via a disk-staged body so multi-GB 4K videos stay O(1) RAM.
    func uploadFile(
        deviceId: String,
        item: LocalMediaItem,
        fileURL: URL,
        companionURL: URL?,
        syncAlbumName: Bool,
        onBytesTransferred: ((Int64) -> Void)? = nil
    ) async throws -> UploadResponse {
        let boundary = "Boundary-\(UUID().uuidString)"
        let multipartURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("ims_upload_\(UUID().uuidString).multipart")
        defer { try? FileManager.default.removeItem(at: multipartURL) }

        FileManager.default.createFile(atPath: multipartURL.path, contents: nil)
        let outHandle = try FileHandle(forWritingTo: multipartURL)
        defer { try? outHandle.close() }

        func appendTextField(name: String, value: String) throws {
            let chunk = "--\(boundary)\r\nContent-Disposition: form-data; name=\"\(name)\"\r\n\r\n\(value)\r\n"
            try outHandle.write(contentsOf: Data(chunk.utf8))
        }

        try appendTextField(name: "device_id", value: deviceId)
        try appendTextField(name: "local_id", value: item.localId)
        try appendTextField(name: "original_filename", value: item.displayName)
        try appendTextField(name: "media_type", value: item.mediaType)
        try appendTextField(name: "taken_at", value: String(item.takenAtSeconds))
        try appendTextField(name: "modified_at", value: String(item.modifiedAtSeconds))
        if syncAlbumName, let album = item.albumName?.trimmingCharacters(in: .whitespacesAndNewlines), !album.isEmpty {
            try appendTextField(name: "album_name", value: album)
        }

        if let video = companionURL {
            let header = "--\(boundary)\r\nContent-Disposition: form-data; name=\"live_photo_video\"; filename=\"paired.mov\"\r\nContent-Type: video/quicktime\r\n\r\n"
            try outHandle.write(contentsOf: Data(header.utf8))
            let input = try FileHandle(forReadingFrom: video)
            defer { try? input.close() }
            var size = 0
            while let chunk = try input.read(upToCount: 256 * 1024), !chunk.isEmpty {
                try Task.checkCancellation()
                size += chunk.count
                guard size <= 64 * 1024 * 1024 else { throw CoordinatorApiError.integrityError("伴生视频超过 64 MiB") }
                try outHandle.write(contentsOf: chunk)
            }
            guard size > 0 else { throw CoordinatorApiError.integrityError("伴生视频为空") }
            try outHandle.write(contentsOf: Data("\r\n".utf8))
        }
        let safeFilename = item.displayName.replacingOccurrences(of: "\"", with: "_")
        let fileHeader = "--\(boundary)\r\nContent-Disposition: form-data; name=\"file\"; filename=\"\(safeFilename)\"\r\nContent-Type: \(item.mimeType)\r\n\r\n"
        try outHandle.write(contentsOf: Data(fileHeader.utf8))

        let inHandle = try FileHandle(forReadingFrom: fileURL)
        defer { try? inHandle.close() }
        var totalFileBytes: Int64 = 0
        while true {
            let chunk = try inHandle.read(upToCount: 256 * 1024) ?? Data()
            if chunk.isEmpty { break }
            try outHandle.write(contentsOf: chunk)
            totalFileBytes += Int64(chunk.count)
        }

        let footer = "\r\n--\(boundary)--\r\n"
        try outHandle.write(contentsOf: Data(footer.utf8))
        try outHandle.synchronize()
        try outHandle.close()

        var req = try makeRequest(path: "/api/v1/sync/upload", method: "POST")
        req.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")

        let (data, response) = try await session.upload(for: req, fromFile: multipartURL)
        guard let http = response as? HTTPURLResponse else {
            throw CoordinatorApiError.integrityError("非 HTTP 响应")
        }
        guard (200..<300).contains(http.statusCode) else {
            let text = String(data: data, encoding: .utf8) ?? ""
            throw CoordinatorApiError.httpError(http.statusCode, text)
        }
        onBytesTransferred?(totalFileBytes)
        let responseBody = try decoder.decode(UploadResponse.self, from: data)
        if item.isLive && responseBody.livePhotoVideoId?.isEmpty != false {
            throw CoordinatorApiError.integrityError("服务端未确认实况配对")
        }
        return responseBody
    }

    func pullBatch(
        deviceId: String,
        limit: Int = 200,
        cursorTakenAt: Int64? = nil,
        cursorAssetId: String? = nil,
        selectedAlbums: [String?]? = nil,
        order: String? = nil
    ) async throws -> PullBatchResponse {
        var components = URLComponents()
        components.path = "/api/v1/sync/pull-batch"
        var items: [URLQueryItem] = [
            URLQueryItem(name: "device_id", value: deviceId),
            URLQueryItem(name: "limit", value: String(limit)),
        ]
        if let ts = cursorTakenAt {
            items.append(URLQueryItem(name: "cursor_taken_at", value: String(ts)))
        }
        if let aid = cursorAssetId, !aid.isEmpty {
            items.append(URLQueryItem(name: "cursor_asset_id", value: aid))
        }
        if let selected = selectedAlbums {
            let jsonData = try encoder.encode(selected)
            if let jsonStr = String(data: jsonData, encoding: .utf8) {
                items.append(URLQueryItem(name: "albums_json", value: jsonStr))
            }
        }
        if let order = order, !order.isEmpty {
            items.append(URLQueryItem(name: "order", value: order))
        }
        components.queryItems = items
        guard let pathWithQuery = components.string else {
            throw CoordinatorApiError.invalidURL("pull-batch query encoding failed")
        }
        let req = try makeRequest(path: pathWithQuery, method: "GET")
        return try await performJSON(req)
    }

    func fetchThumbnailBytes(assetId: String, size: String = "thumbnail") async -> Data? {
        let cleanSize = (size == "preview") ? "preview" : "thumbnail"
        guard let encodedId = assetId.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) else {
            return nil
        }
        guard let req = try? makeRequest(path: "/api/v1/sync/thumbnail/\(encodedId)?size=\(cleanSize)", method: "GET") else {
            return nil
        }
        do {
            let (data, response) = try await session.data(for: req)
            guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode), !data.isEmpty else {
                return nil
            }
            return data
        } catch {
            return nil
        }
    }

    /// Streams download directly to disk via URLSession.download, then verifies Content-Length,
    /// SHA-1 (when unpatched), and JPEG/PNG framing (when EXIF-patched).
    func downloadToTempFile(
        assetId: String,
        patchExif: Bool,
        targetURL: URL,
        expectedRawSha1: String? = nil,
        onBytesTransferred: ((Int64) -> Void)? = nil
    ) async throws -> DownloadedFileResult {
        guard let encodedId = assetId.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) else {
            throw CoordinatorApiError.invalidURL(assetId)
        }
        let req = try makeRequest(
            path: "/api/v1/sync/download/\(encodedId)?patch_exif=\(patchExif ? "true" : "false")",
            method: "GET"
        )
        let (tempLocation, response) = try await session.download(for: req)
        defer { try? FileManager.default.removeItem(at: tempLocation) }

        guard let http = response as? HTTPURLResponse else {
            throw CoordinatorApiError.integrityError("非 HTTP 下载响应")
        }
        guard (200..<300).contains(http.statusCode) else {
            let errBody = (try? String(contentsOf: tempLocation, encoding: .utf8)) ?? ""
            throw CoordinatorApiError.httpError(http.statusCode, errBody)
        }

        let patched = (http.value(forHTTPHeaderField: "x-exif-patched") ?? "")
            .lowercased() == "true"

        try? FileManager.default.removeItem(at: targetURL)
        try FileManager.default.moveItem(at: tempLocation, to: targetURL)

        do {
            let attrs = try FileManager.default.attributesOfItem(atPath: targetURL.path)
            let actualSize = (attrs[.size] as? NSNumber)?.int64Value ?? 0
            if actualSize <= 0 {
                throw CoordinatorApiError.integrityError("下载了 0 字节文件（\(assetId)）")
            }
            if http.expectedContentLength > 0 && actualSize != http.expectedContentLength {
                throw CoordinatorApiError.integrityError(
                    "下载被截断：预期 \(http.expectedContentLength) B，实际 \(actualSize) B"
                )
            }

            let verification = try Self.hashAndInspectFile(at: targetURL)
            if !patched,
               let expected = expectedRawSha1,
               !expected.isEmpty,
               verification.sha1Hex.caseInsensitiveCompare(expected) != .orderedSame {
                throw CoordinatorApiError.integrityError(
                    "SHA-1 校验失败：预期 \(expected.prefix(12))，实际 \(verification.sha1Hex.prefix(12))"
                )
            }
            if patched {
                let validJpeg = verification.first0 == 0xFF && verification.first1 == 0xD8 &&
                    verification.prevLast == 0xFF && verification.last == 0xD9
                let validPng = verification.first0 == 0x89 && verification.first1 == 0x50
                if !validJpeg && !validPng {
                    throw CoordinatorApiError.integrityError("EXIF 补写后图片帧尾校验失败（\(assetId)）")
                }
            }
            onBytesTransferred?(actualSize)
            return DownloadedFileResult(
                fileURL: targetURL,
                sha1Hex: verification.sha1Hex,
                fileSize: actualSize,
                exifPatched: patched
            )
        } catch {
            try? FileManager.default.removeItem(at: targetURL)
            throw error
        }
    }

    func ackPulled(_ payload: AckPulledRequest) async throws -> AckPulledResponse {
        var req = try makeRequest(path: "/api/v1/sync/ack-pulled", method: "POST")
        req.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        req.httpBody = try encoder.encode(payload)
        return try await performJSON(req)
    }

    private struct FileInspection {
        let sha1Hex: String
        let first0: UInt8
        let first1: UInt8
        let prevLast: UInt8
        let last: UInt8
    }

    static func computeFileSha1Hex(at url: URL) throws -> String {
        try hashAndInspectFile(at: url).sha1Hex
    }

    private static func hashAndInspectFile(at url: URL) throws -> FileInspection {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }

        var hasher = Insecure.SHA1()
        var first0: UInt8 = 0
        var first1: UInt8 = 0
        var prevLast: UInt8 = 0
        var last: UInt8 = 0
        var totalRead: Int64 = 0

        while true {
            let chunk = try handle.read(upToCount: 256 * 1024) ?? Data()
            if chunk.isEmpty { break }
            if totalRead == 0 {
                first0 = chunk[chunk.startIndex]
                if chunk.count >= 2 {
                    first1 = chunk[chunk.index(after: chunk.startIndex)]
                }
            } else if totalRead == 1 {
                first1 = chunk[chunk.startIndex]
            }
            if chunk.count >= 2 {
                prevLast = chunk[chunk.index(chunk.endIndex, offsetBy: -2)]
                last = chunk[chunk.index(before: chunk.endIndex)]
            } else {
                prevLast = last
                last = chunk[chunk.startIndex]
            }
            hasher.update(data: chunk)
            totalRead += Int64(chunk.count)
        }

        let digest = hasher.finalize()
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        return FileInspection(sha1Hex: hex, first0: first0, first1: first1, prevLast: prevLast, last: last)
    }
}
