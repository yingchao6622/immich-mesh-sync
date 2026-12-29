import Foundation
import CryptoKit
import Photos
import SwiftUI
import UIKit

enum SyncRunState: String {
    case idle = "待机"
    case scanning = "扫描中"
    case running = "同步中"
    case paused = "已暂停"
    case completed = "已完成"
    case cancelled = "已停止"
    case failed = "出错"
}

struct SyncOptions: Equatable {
    var enableUpload: Bool = true
    var enablePull: Bool = true
    var enableArchiveDeletes: Bool = true
    /// nil = pull all cloud albums; non-null = pull only selected album keys ("__unassigned__" represents nil albumName).
    var selectedPullAlbumKeys: Set<String>? = nil

    static let unassignedKey = "__unassigned__"

    static func albumKey(for albumName: String?) -> String {
        albumName ?? unassignedKey
    }
}

struct LocalAlbumSummary: Identifiable, Hashable {
    let albumName: String?
    let count: Int
    let totalBytes: Int64
    let coverLocalId: String?
    let items: [LocalMediaItem]

    var id: String { albumName ?? "__local_unassigned__" }
}

struct SyncPlan {
    let localItems: [LocalMediaItem]
    let localById: [String: LocalMediaItem]
    let availableStorageBytes: Int64
    let manifest: ManifestResponse
    let uploadCandidates: [LocalMediaItem]
    let uploadCandidateBytes: Int64
    let uploadAlbums: [LocalAlbumSummary]
    let scanComplete: Bool
    let scannedAt: Date
}

struct FailedSyncItem: Identifiable {
    let id = UUID()
    let direction: String
    let filename: String
    let error: String
}

struct SyncProgress {
    var runState: SyncRunState = .idle
    var phase: String = "就绪"
    var current: Int = 0
    var total: Int = 0
    var bytesTransferred: Int64 = 0
    var speedBytesPerSec: Double = 0.0
    var uploadedCount: Int = 0
    var linkedCount: Int = 0
    var pulledCount: Int = 0
    var archivedCount: Int = 0
    var failedItems: [FailedSyncItem] = []
}

struct PendingDeleteConfirm: Identifiable {
    let id = UUID()
    let count: Int
    let reason: String?
    let resolve: (Bool) -> Void
}

/// Async concurrency-safe pause/cancel controller.
actor SyncControlActor {
    private var paused = false
    private var cancelled = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func reset() {
        paused = false
        cancelled = false
        resumeAllWaiters()
    }

    func pause() {
        paused = true
    }

    func resume() {
        paused = false
        resumeAllWaiters()
    }

    func cancel() {
        cancelled = true
        paused = false
        resumeAllWaiters()
    }

    func isPausedState() -> Bool { paused }
    func isCancelledState() -> Bool { cancelled }

    func checkGate(
        onEnterPause: (@Sendable () async -> Void)? = nil,
        onResume: (@Sendable () async -> Void)? = nil
    ) async throws {
        if cancelled { throw CancellationError() }
        if paused {
            await onEnterPause?()
            while paused && !cancelled {
                await withCheckedContinuation { cont in
                    waiters.append(cont)
                }
            }
            if cancelled { throw CancellationError() }
            await onResume?()
        }
    }

    private func resumeAllWaiters() {
        let pending = waiters
        waiters.removeAll()
        for w in pending {
            w.resume()
        }
    }
}

/// Async semaphore to bound TaskGroup concurrency cleanly.
actor AsyncSemaphore {
    private var value: Int
    private var waiters: [CheckedContinuation<Void, Never>] = []

    init(value: Int) {
        self.value = max(1, value)
    }

    func acquire() async {
        if value > 0 {
            value -= 1
            return
        }
        await withCheckedContinuation { cont in
            waiters.append(cont)
        }
    }

    func release() {
        if let next = waiters.first {
            waiters.removeFirst()
            next.resume()
        } else {
            value += 1
        }
    }

    func withPermit<T>(_ operation: () async throws -> T) async rethrows -> T {
        await acquire()
        defer { release() }
        return try await operation()
    }
}

/// Thread-safe moving-window throughput tracker.
private actor SpeedTracker {
    private var totalBytes: Int64 = 0
    private var windowBytes: Int64 = 0
    private var lastSample = Date()

    func add(_ delta: Int64) -> (total: Int64, speed: Double)? {
        totalBytes += delta
        windowBytes += delta
        let now = Date()
        let elapsed = now.timeIntervalSince(lastSample)
        if elapsed >= 0.5 {
            let speed = Double(windowBytes) / elapsed
            windowBytes = 0
            lastSample = now
            return (totalBytes, speed)
        }
        return nil
    }

    func resetSpeed() -> Int64 {
        windowBytes = 0
        lastSample = Date()
        return totalBytes
    }
}

@MainActor
final class SyncRunner: ObservableObject {
    @Published var settings: SyncSettings
    @Published var options = SyncOptions()
    @Published var progress = SyncProgress()
    @Published var syncPlan: SyncPlan?
    @Published var healthInfo: HealthResponse?
    @Published var photoAuthStatus: PHAuthorizationStatus
    @Published var logs: [String] = []
    @Published var isPausedRequested = false
    @Published var isToolBusy = false
    @Published var pendingDeleteConfirm: PendingDeleteConfirm?

    let gallery = GalleryRepository()
    private let settingsStore = SettingsStore()
    private let controller = SyncControlActor()
    private var activeTask: Task<Void, Never>?

    var isScanning: Bool { progress.runState == .scanning }
    var isSyncRunning: Bool {
        progress.runState == .running || progress.runState == .paused
    }
    var isBusy: Bool { isScanning || isSyncRunning || isToolBusy }

    init() {
        self.settings = settingsStore.load()
        self.photoAuthStatus = gallery.authorizationStatus()
    }

    func saveSettings(_ updated: SyncSettings) {
        guard settingsStore.save(updated) else {
            appendLog("无法将令牌保存到钥匙串，设置未更改")
            return
        }
        settings = updated
    }

    func refreshPhotoAuthStatus() {
        photoAuthStatus = gallery.authorizationStatus()
    }

    func requestPhotoPermissions() {
        Task {
            let status = await gallery.requestAuthorization()
            photoAuthStatus = status
            if status == .authorized {
                appendLog("✅ 已授予全部照片访问权限")
            } else if status == .limited {
                appendLog("⚠️ 当前为「受限访问」，建议在系统设置中改为「所有照片」以支持全量同步")
            } else {
                appendLog("❌ 未获得相册访问权限")
            }
        }
    }

    func appendLog(_ message: String) {
        logs.append("[\(Formatters.nowLogTime())] \(message)")
        if logs.count > 1000 {
            logs.removeFirst(logs.count - 1000)
        }
    }

    func clearLogs() {
        logs.removeAll()
    }

    func togglePause() {
        Task {
            if isPausedRequested {
                isPausedRequested = false
                await controller.resume()
            } else {
                isPausedRequested = true
                await controller.pause()
                appendLog("⏸️ 正在等待当前文件完成后安全暂停...")
            }
        }
    }

    func cancelSync() {
        Task {
            isPausedRequested = false
            await controller.cancel()
            activeTask?.cancel()
            appendLog("🛑 正在安全停止同步并上报已完成断点...")
        }
    }

    func checkHealth() {
        guard !isBusy else { return }
        isToolBusy = true
        let currentSettings = settings
        Task {
            defer { isToolBusy = false }
            let api = CoordinatorApi(
                baseUrl: currentSettings.serverUrl,
                token: currentSettings.syncToken,
                maxConcurrency: 4
            )
            do {
                let res = try await api.healthCheck()
                healthInfo = res
                appendLog(
                    "💚 服务端健康：Immich \(res.immichVersion ?? "unknown")（可达=\(res.immichReachable)），已追踪 \(res.trackedAssets) 项"
                )
            } catch {
                appendLog("❌ 健康检查失败：\(error.localizedDescription)")
            }
        }
    }

    func bootstrapImmich() {
        guard !isBusy else { return }
        isToolBusy = true
        let currentSettings = settings
        Task {
            defer { isToolBusy = false }
            let api = CoordinatorApi(
                baseUrl: currentSettings.serverUrl,
                token: currentSettings.syncToken,
                maxConcurrency: 4
            )
            do {
                appendLog("🚀 开始引导导入已有 Immich 图库索引...")
                let res = try await api.bootstrapImmich()
                appendLog(
                    "✅ 引导导入完成：更新 \(res.importedOrUpdated) 项（活跃 \(res.activeCount) / 留存 \(res.archivedCount)）"
                )
            } catch {
                appendLog("❌ 引导导入失败：\(error.localizedDescription)")
            }
        }
    }

    func triggerScanPreview(onCompleted: (() -> Void)? = nil) {
        guard !isBusy else { return }
        let currentSettings = settings
        setIdleTimer(currentSettings.keepScreenOn)
        activeTask = Task {
            defer { setIdleTimer(false) }
            do {
                let plan = try await runScanAndPreview(settings: currentSettings)
                syncPlan = plan
                options.selectedPullAlbumKeys = nil
                onCompleted?()
            } catch {
                appendLog("❌ 扫描预览失败：\(error.localizedDescription)")
            }
        }
    }

    func triggerSync(useExistingPlan: Bool) {
        guard !isBusy else { return }
        let currentSettings = settings
        let currentOptions = options
        let planToUse = useExistingPlan ? syncPlan : nil
        isPausedRequested = false
        setIdleTimer(currentSettings.keepScreenOn)

        activeTask = Task {
            defer {
                setIdleTimer(false)
                isPausedRequested = false
            }
            await runExecuteSync(
                settings: currentSettings,
                options: currentOptions,
                existingPlan: planToUse
            )
        }
    }

    private func setIdleTimer(_ keepOn: Bool) {
        UIApplication.shared.isIdleTimerDisabled = keepOn
    }

    private func requestDeleteConfirmation(count: Int, reason: String?) async -> Bool {
        await withCheckedContinuation { cont in
            pendingDeleteConfirm = PendingDeleteConfirm(count: count, reason: reason) { confirmed in
                self.pendingDeleteConfirm = nil
                cont.resume(returning: confirmed)
            }
        }
    }

    // MARK: - Core Dry-Run Scan

    private func pendingAckFolder(_ settings: SyncSettings) throws -> URL {
        let scope = settings.serverUrl + "\n" + settings.deviceId
        let digest = SHA256.hash(data: Data(scope.utf8)).map { String(format: "%02x", $0) }.joined()
        let appData = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                  appropriateFor: nil, create: true)
        var folder = appData.appendingPathComponent("pull-ack-" + digest, isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try folder.setResourceValues(values)
        return folder
    }

    private func ackFile(_ folder: URL, _ row: AckPulledItemDto) -> URL {
        let key = SHA256.hash(data: Data(row.localId.utf8)).map { String(format: "%02x", $0) }.joined()
        return folder.appendingPathComponent(key + ".json")
    }

    private func recoverAcks(_ settings: SyncSettings, _ api: CoordinatorApi,
                             _ local: [String: LocalMediaItem]) async throws {
        let folder = try pendingAckFolder(settings)
        let files = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
        var restored = 0
        for url in files where url.pathExtension == "json" {
            try Task.checkCancellation()
            let item = try JSONDecoder().decode(AckPulledItemDto.self, from: Data(contentsOf: url))
            guard let existing = local[item.localId] else { continue }
            let actual = try await gallery.computeSha1Hex(for: item.localId)
            if existing.fileSize == item.fileSize && actual.lowercased() == item.localSha1.lowercased() {
                let request = AckPulledRequest(deviceId: settings.deviceId, items: [item],
                                               cursorTakenAt: nil, cursorAssetId: nil)
                let response = try await api.ackPulled(request)
                guard response.acknowledged == 1 else {
                    throw CoordinatorApiError.integrityError("服务端未确认落盘项")
                }
                restored += 1
            }
            try FileManager.default.removeItem(at: url)
        }
        if restored > 0 { appendLog("已校验并补报 \(restored) 个落盘项") }
    }

    private func runScanAndPreview(settings: SyncSettings) async throws -> SyncPlan {
        await controller.reset()
        progress = SyncProgress(runState: .scanning, phase: "正在扫描本机相册并生成预览...")

        let api = CoordinatorApi(
            baseUrl: settings.serverUrl,
            token: settings.syncToken,
            maxConcurrency: settings.maxNetworkConcurrency
        )

        do {
            appendLog("🔍 注册 iOS 设备并连接协调服务...")
            _ = try await api.registerDevice(
                RegisterDeviceRequest(
                    deviceId: settings.deviceId,
                    platform: "ios",
                    deviceName: settings.deviceName
                )
            )

            appendLog("🔍 扫描本机 PhotoKit 轻量清单...")
            let repo = gallery
            let (localItems, availBytes, complete): ([LocalMediaItem], Int64, Bool) = try await Task.detached(priority: .userInitiated) {
                let (items, complete) = try repo.scanAllMedia()
                let freeBytes = repo.availableStorageBytes()
                return (items, freeBytes, complete)
            }.value

            var localById: [String: LocalMediaItem] = [:]
            localById.reserveCapacity(localItems.count)
            for item in localItems {
                localById[item.localId] = item
            }

            appendLog("扫描完成：本机 \(localItems.count) 项，可用空间 \(Formatters.formatBytes(availBytes))")

            try await recoverAcks(settings, api, localById)
            let manifestItems = localItems.map {
                ManifestItemDto(
                    localId: $0.localId,
                    fileSize: $0.fileSize,
                    modifiedAt: $0.modifiedAtSeconds,
                    takenAt: $0.takenAtSeconds
                )
            }
            if !complete { appendLog("⚠️ 权限受限、云端占位或扫描不完整，本次禁止删除传播") }
            let manifest = try await api.submitManifestGzip(
                ManifestRequest(
                    scanComplete: complete,
                    deviceId: settings.deviceId,
                    availableStorageBytes: availBytes,
                    items: manifestItems
                )
            )

            let uploadCandidates = manifest.needHashLocalIds.compactMap { localById[$0] }
            let uploadBytes = uploadCandidates.reduce(Int64(0)) { $0 + $1.fileSize }

            let groupedUpload = Dictionary(grouping: uploadCandidates) { item -> String in
                let trimmed = item.albumName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                return trimmed.isEmpty ? "__local_unassigned__" : trimmed
            }
            let uploadAlbums: [LocalAlbumSummary] = groupedUpload.map { key, list in
                let sortedNewest = list.sorted { $0.takenAtSeconds > $1.takenAtSeconds }
                let total = sortedNewest.reduce(Int64(0)) { $0 + $1.fileSize }
                return LocalAlbumSummary(
                    albumName: key == "__local_unassigned__" ? nil : key,
                    count: sortedNewest.count,
                    totalBytes: total,
                    coverLocalId: sortedNewest.first?.localId,
                    items: sortedNewest
                )
            }.sorted { $0.count > $1.count }

            let plan = SyncPlan(
                localItems: localItems,
                localById: localById,
                availableStorageBytes: availBytes,
                manifest: manifest,
                uploadCandidates: uploadCandidates,
                uploadCandidateBytes: uploadBytes,
                uploadAlbums: uploadAlbums,
                scanComplete: complete,
                scannedAt: Date()
            )

            appendLog(
                "📋 预览就绪：待查重/上传 \(uploadCandidates.count) 项（\(Formatters.formatBytes(uploadBytes))），" +
                    "待拉取 \(manifest.pullSummary.missingCount) 项 / \(manifest.pullSummary.albums.count) 个云端相册" +
                    "（\(Formatters.formatBytes(manifest.pullSummary.missingTotalBytes))），" +
                    "本机已删 \(manifest.deletedCandidates.count) 项"
            )
            progress = SyncProgress(runState: .idle, phase: "预览已就绪，请确认后开始同步")
            return plan
        } catch {
            progress.runState = .failed
            progress.phase = "扫描失败：\(error.localizedDescription)"
            throw error
        }
    }

    // MARK: - Core Sync Execution

    private func isNonRetryableError(_ error: Error) -> Bool {
        let msg = error.localizedDescription
        let pattern = #"\bHTTP\s+(400|401|403|404|405|409|413|422)\b|\((400|401|403|404|405|409|413|422)\)"#
        return msg.range(of: pattern, options: .regularExpression) != nil
    }

    private func withRetry<T>(
        maxRetries: Int,
        label: String,
        operation: () async throws -> T
    ) async throws -> T {
        var attempt = 0
        while true {
            try await controller.checkGate()
            do {
                return try await operation()
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                if isNonRetryableError(error) || attempt >= maxRetries { throw error }
                attempt += 1
                let expMs = min(15_000, 1_000 * (1 << min(attempt - 1, 4)))
                let jitterMs = Int.random(in: 0..<400)
                let backoffMs = expMs + jitterMs
                let backoffLabel = String(format: "%.1f", Double(backoffMs) / 1000.0)
                appendLog("⚠️ \(label) 失败（第 \(attempt)/\(maxRetries) 次重试，\(backoffLabel)s 后）：\(error.localizedDescription)")
                try await Task.sleep(nanoseconds: UInt64(backoffMs) * 1_000_000)
            }
        }
    }

    private func runExecuteSync(
        settings: SyncSettings,
        options: SyncOptions,
        existingPlan: SyncPlan?
    ) async {
        let plan: SyncPlan
        if let existingPlan {
            plan = existingPlan
        } else {
            do {
                plan = try await runScanAndPreview(settings: settings)
                syncPlan = plan
            } catch {
                return
            }
        }

        await controller.reset()
        let api = CoordinatorApi(
            baseUrl: settings.serverUrl,
            token: settings.syncToken,
            maxConcurrency: settings.maxNetworkConcurrency
        )
        let speedTracker = SpeedTracker()
        let repo = gallery

        var uploadedCount = 0
        var linkedCount = 0
        var pulledCount = 0
        var archivedCount = 0
        var failedItems: [FailedSyncItem] = []

        func updateProgress(phase: String, current: Int, total: Int, state: SyncRunState = .running) {
            progress.runState = state
            progress.phase = phase
            progress.current = current
            progress.total = total
            progress.uploadedCount = uploadedCount
            progress.linkedCount = linkedCount
            progress.pulledCount = pulledCount
            progress.archivedCount = archivedCount
            progress.failedItems = failedItems
        }

        func recordBytes(_ delta: Int64) async {
            if let sample = await speedTracker.add(delta) {
                progress.bytesTransferred = sample.total
                progress.speedBytesPerSec = sample.speed
            }
        }

        func gate(phaseBefore: String, current: Int, total: Int, onPauseFlush: (() async -> Void)? = nil) async throws {
            try await controller.checkGate(
                onEnterPause: { [weak self] in
                    let totalBytes = await speedTracker.resetSpeed()
                    await onPauseFlush?()
                    await MainActor.run {
                        self?.progress.bytesTransferred = totalBytes
                        self?.progress.speedBytesPerSec = 0
                        self?.appendLog("⏸️ 同步已暂停，进度已安全保存")
                        self?.progress.runState = .paused
                        self?.progress.phase = "已暂停（点击继续恢复）"
                    }
                },
                onResume: { [weak self] in
                    await MainActor.run {
                        self?.appendLog("▶️ 同步已继续")
                        self?.progress.runState = .running
                        self?.progress.phase = phaseBefore
                    }
                }
            )
        }

        do {
            updateProgress(phase: "准备同步...", current: 0, total: 0)

            if plan.manifest.restoredFromRetentionCount > 0 {
                appendLog("♻️ 检测到 \(plan.manifest.restoredFromRetentionCount) 张照片已在 Immich Web 恢复")
            }

            if !plan.manifest.pendingLocalCleanup.isEmpty {
                appendLog("ℹ️ 提示：有 \(plan.manifest.pendingLocalCleanup.count) 张本机照片已在其他设备移入留存区")
            }

            // 1. Concurrent Streaming SHA-1 + Dedup FIRST so re-indexed local assets link before confirmDeletes.
            let hasDeleteCandidates = options.enableArchiveDeletes &&
                plan.manifest.manifestId != nil &&
                gallery.authorizationStatus() == .authorized &&
                !plan.manifest.deletedCandidates.isEmpty

            var toUpload: [LocalMediaItem] = []
            if (options.enableUpload || hasDeleteCandidates) && !plan.uploadCandidates.isEmpty {
                let candidates = plan.uploadCandidates
                let hashTotal = candidates.count
                var hashedDone = 0
                let hashSem = AsyncSemaphore(value: settings.hashConcurrency)
                appendLog("⚡ 使用 \(settings.hashConcurrency) 并发计算 \(hashTotal) 项流式 SHA-1 并查重...")
                updateProgress(phase: "计算流式 SHA-1", current: 0, total: hashTotal)

                for chunkStart in stride(from: 0, to: candidates.count, by: 200) {
                    try await gate(phaseBefore: "计算流式 SHA-1", current: hashedDone, total: hashTotal)
                    let chunkEnd = min(chunkStart + 200, candidates.count)
                    let chunk = Array(candidates[chunkStart..<chunkEnd])

                    var hashedPairs: [(LocalMediaItem, HashCheckItemDto)] = []
                    try await withThrowingTaskGroup(of: (LocalMediaItem, HashCheckItemDto?, String?).self) { group in
                        for item in chunk {
                            if item.isLive {
                                if options.enableUpload {
                                    toUpload.append(item)
                                }
                                hashedDone += 1
                                continue
                            }
                            group.addTask {
                                try await hashSem.withPermit {
                                    try await self.controller.checkGate()
                                    do {
                                        let sha1 = try await repo.computeSha1Hex(for: item.localId)
                                        let dto = HashCheckItemDto(
                                            localId: item.localId,
                                            sha1: sha1,
                                            fileSize: item.fileSize,
                                            modifiedAt: item.modifiedAtSeconds
                                        )
                                        return (item, dto, nil)
                                    } catch is CancellationError {
                                        throw CancellationError()
                                    } catch {
                                        return (item, nil, error.localizedDescription)
                                    }
                                }
                            }
                        }

                        for try await (item, dto, errMsg) in group {
                            hashedDone += 1
                            if let dto {
                                hashedPairs.append((item, dto))
                            } else if let errMsg {
                                failedItems.append(FailedSyncItem(direction: "哈希", filename: item.displayName, error: errMsg))
                            }
                            if hashedDone % 10 == 0 || hashedDone == hashTotal {
                                updateProgress(phase: "计算流式 SHA-1", current: hashedDone, total: hashTotal)
                            }
                        }
                    }

                    if !hashedPairs.isEmpty {
                        let chk = try await withRetry(maxRetries: settings.maxRetries, label: "批量哈希查重") {
                            try await api.checkHashes(deviceId: settings.deviceId, items: hashedPairs.map(\.1))
                        }
                        let missingSet = Set(chk.missingLocalIds)
                        let linkedInChunk = hashedPairs.count - missingSet.count
                        if linkedInChunk > 0 {
                            linkedCount += linkedInChunk
                        }
                        if options.enableUpload {
                            for (item, _) in hashedPairs where missingSet.contains(item.localId) {
                                toUpload.append(item)
                            }
                        }
                    }
                }
            }

            // 2. Archive confirmed local deletions AFTER hash linking (refresh manifest if new links were created).
            if hasDeleteCandidates {
                let activeManifest: ManifestResponse
                if linkedCount > 0 {
                    let manifestItems = plan.localItems.map {
                        ManifestItemDto(
                            localId: $0.localId,
                            fileSize: $0.fileSize,
                            modifiedAt: $0.modifiedAtSeconds,
                            takenAt: $0.takenAtSeconds
                        )
                    }
                    let complete = plan.scanComplete && !plan.localItems.isEmpty && gallery.authorizationStatus() == .authorized
                    activeManifest = try await api.submitManifestGzip(
                        ManifestRequest(
                            scanComplete: complete,
                            deviceId: settings.deviceId,
                            availableStorageBytes: plan.availableStorageBytes,
                            items: manifestItems
                        )
                    )
                } else {
                    activeManifest = plan.manifest
                }

                if let activeManifestId = activeManifest.manifestId, !activeManifest.deletedCandidates.isEmpty {
                    try await gate(phaseBefore: "处理删除留存", current: 0, total: activeManifest.deletedCandidates.count)
                    let proceed: Bool
                    if activeManifest.requiresDeleteConfirm {
                        appendLog("⚠️ 触发删除熔断（\(activeManifest.deletedCandidates.sizeString)），等待确认...")
                        proceed = await requestDeleteConfirmation(
                            count: activeManifest.deletedCandidates.count,
                            reason: activeManifest.deleteConfirmReason
                        )
                    } else {
                        proceed = true
                    }

                    if proceed {
                        let res = try await withRetry(maxRetries: settings.maxRetries, label: "归档留存") {
                            try await api.confirmDeletes(
                                manifestId: activeManifestId,
                                deviceId: settings.deviceId,
                                localIds: activeManifest.deletedCandidates.map(\.localId)
                            )
                        }
                        archivedCount = res.archivedCount
                        updateProgress(phase: "已归档留存 \(archivedCount) 项", current: archivedCount, total: archivedCount)
                        appendLog("📦 已将 \(res.archivedCount) 张本地删除照片移入 Immich 留存相册")
                    } else {
                        appendLog("⏭️ 已跳过本次删除归档确认")
                    }
                } else if linkedCount > 0 {
                    appendLog("🛡️ 检测到本地移动/重建索引的照片已重新关联，跳过误归档")
                }
            }

            // 3. Two-Lane Streaming Upload for genuinely missing local files
            if options.enableUpload {
                if !toUpload.isEmpty {
                    let threshold = settings.largeFileThresholdBytes
                    let smallFiles = toUpload.filter { $0.fileSize < threshold }
                    let largeFiles = toUpload.filter { $0.fileSize >= threshold }
                    let uploadTotal = toUpload.count
                    var uploadDone = 0

                    appendLog(
                        "🚀 开始高并发双车道上传：小文件 \(smallFiles.count) 个（\(settings.smallUploadConcurrency) 并发），" +
                            "大视频 \(largeFiles.count) 个（\(settings.largeUploadConcurrency) 并发），" +
                            "已秒传关联 \(linkedCount) 个"
                    )
                    updateProgress(phase: "并发上传中", current: 0, total: uploadTotal)

                    let smallSem = AsyncSemaphore(value: settings.smallUploadConcurrency)
                    let largeSem = AsyncSemaphore(value: settings.largeUploadConcurrency)

                    try await withThrowingTaskGroup(of: (LocalMediaItem, String?).self) { group in
                        for item in smallFiles {
                            group.addTask {
                                try await smallSem.withPermit {
                                    try await self.controller.checkGate()
                                    do {
                                        let exported = try await repo.exportAssetToTempFile(
                                            localId: item.localId,
                                            filename: item.displayName
                                        )
                                        defer { try? FileManager.default.removeItem(at: exported) }
                                        let companion = item.isLive ? try await repo.exportCompanion(item.localId) : nil
                                        defer { if let video = companion { try? FileManager.default.removeItem(at: video) } }
                                        _ = try await self.withRetry(maxRetries: settings.maxRetries, label: "上传 \(item.displayName)") {
                                            try await api.uploadFile(
                                                deviceId: settings.deviceId,
                                                item: item,
                                                fileURL: exported,
                                                companionURL: companion,
                                                syncAlbumName: settings.syncAlbumsOnUpload,
                                                onBytesTransferred: { delta in
                                                    Task { await recordBytes(delta) }
                                                }
                                            )
                                        }
                                        return (item, nil)
                                    } catch is CancellationError {
                                        throw CancellationError()
                                    } catch {
                                        return (item, error.localizedDescription)
                                    }
                                }
                            }
                        }

                        for big in largeFiles {
                            group.addTask {
                                try await largeSem.withPermit {
                                    try await self.controller.checkGate()
                                    await MainActor.run {
                                        self.appendLog("🎬 上传大文件：\(big.displayName)（\(Formatters.formatBytes(big.fileSize))）")
                                    }
                                    do {
                                        let exported = try await repo.exportAssetToTempFile(
                                            localId: big.localId,
                                            filename: big.displayName
                                        )
                                        defer { try? FileManager.default.removeItem(at: exported) }
                                        let companion = big.isLive ? try await repo.exportCompanion(big.localId) : nil
                                        defer { if let video = companion { try? FileManager.default.removeItem(at: video) } }
                                        _ = try await self.withRetry(maxRetries: settings.maxRetries, label: "上传 \(big.displayName)") {
                                            try await api.uploadFile(
                                                deviceId: settings.deviceId,
                                                item: big,
                                                fileURL: exported,
                                                companionURL: companion,
                                                syncAlbumName: settings.syncAlbumsOnUpload,
                                                onBytesTransferred: { delta in
                                                    Task { await recordBytes(delta) }
                                                }
                                            )
                                        }
                                        return (big, nil)
                                    } catch is CancellationError {
                                        throw CancellationError()
                                    } catch {
                                        return (big, error.localizedDescription)
                                    }
                                }
                            }
                        }

                        for try await (item, errMsg) in group {
                            uploadDone += 1
                            if let errMsg {
                                failedItems.append(FailedSyncItem(direction: "上传", filename: item.displayName, error: errMsg))
                                appendLog("❌ 上传失败（已跳过）：\(item.displayName) - \(errMsg)")
                            } else {
                                uploadedCount += 1
                            }
                            updateProgress(phase: "并发上传中", current: uploadDone, total: uploadTotal)
                        }
                    }
                    appendLog("✅ 上传阶段完成：成功 \(uploadedCount)，秒传 \(linkedCount)")
                } else if linkedCount > 0 {
                    appendLog("⚡ 全部 \(linkedCount) 个新增文件均已秒传关联到 Immich 现有资产")
                } else {
                    appendLog("✓ 无新增文件需要上传")
                }
            } else {
                appendLog("⏭️ 已按选择跳过上传阶段")
            }

            // 3. Pipelined Concurrent Download + Strict ASC PhotoKit Insert + Batched Album Sync
            if options.enablePull {
                let cloudAlbums = plan.manifest.pullSummary.albums
                let allKeys = Set(cloudAlbums.map { SyncOptions.albumKey(for: $0.albumName) })
                let selectedKeys = options.selectedPullAlbumKeys
                let useAlbumFilter = selectedKeys != nil && !cloudAlbums.isEmpty && selectedKeys != allKeys

                let targetMissingCount: Int64
                let targetMissingBytes: Int64
                if useAlbumFilter, let selectedKeys {
                    let matched = cloudAlbums.filter { selectedKeys.contains(SyncOptions.albumKey(for: $0.albumName)) }
                    targetMissingCount = matched.reduce(0) { $0 + $1.missingCount }
                    targetMissingBytes = matched.reduce(0) { $0 + $1.missingBytes }
                } else {
                    targetMissingCount = plan.manifest.pullSummary.missingCount
                    targetMissingBytes = plan.manifest.pullSummary.missingTotalBytes
                }

                if useAlbumFilter, let selectedKeys, selectedKeys.isEmpty {
                    appendLog("⏭️ 未勾选任何云端相册，跳过拉取阶段")
                } else if plan.availableStorageBytes < targetMissingBytes {
                    appendLog(
                        "❌ 本机剩余空间不足！待拉取 \(targetMissingCount) 项（约 \(Formatters.formatBytes(targetMissingBytes))），已停止拉取"
                    )
                } else {
                    let pullTotal = max(0, Int(targetMissingCount))
                    let selectedAlbumList: [String?]? = if useAlbumFilter, let selectedKeys {
                        cloudAlbums
                            .filter { selectedKeys.contains(SyncOptions.albumKey(for: $0.albumName)) }
                            .map(\.albumName)
                    } else {
                        nil
                    }
                    let filterDesc = selectedAlbumList != nil ? "，已选 \(selectedAlbumList!.count) 个相册" : ""
                    appendLog("⬇️ 开始流水线升序拉取（预计 \(pullTotal) 项\(filterDesc)，\(settings.downloadConcurrency) 并发下载）...")
                    updateProgress(phase: "流水线拉取中", current: 0, total: pullTotal)

                    let dlDir = FileManager.default.temporaryDirectory.appendingPathComponent("ims_pull_tmp", isDirectory: true)
                    try? FileManager.default.removeItem(at: dlDir)
                    try? FileManager.default.createDirectory(at: dlDir, withIntermediateDirectories: true)

                    let dlSem = AsyncSemaphore(value: settings.downloadConcurrency)
                    var cursorTakenAt: Int64? = nil
                    var cursorAssetId: String? = nil
                    let pendingFolder = try pendingAckFolder(settings)
                    var ackBuffer: [AckPulledItemDto] = []
                    var lastAckedTakenAt: Int64? = nil
                    var lastAckedAssetId: String? = nil
                    var extOrExifRepairedTotal = 0

                    func flushAckBuffer() async {
                        guard !ackBuffer.isEmpty else { return }
                        let toSend = ackBuffer
                        let ts = lastAckedTakenAt
                        let aid = lastAckedAssetId
                        do {
                            let response = try await api.ackPulled(
                                AckPulledRequest(
                                    deviceId: settings.deviceId,
                                    items: toSend,
                                    cursorTakenAt: ts,
                                    cursorAssetId: aid
                                )
                            )
                            guard response.acknowledged == toSend.count else {
                                throw CoordinatorApiError.integrityError("落盘确认数量不一致")
                            }
                            for item in toSend {
                                try? FileManager.default.removeItem(at: ackFile(pendingFolder, item))
                            }
                            ackBuffer.removeAll()
                        } catch {
                            appendLog("⚠️ 确认断点上报失败（下次同步会自动去重关联）：\(error.localizedDescription)")
                        }
                    }

                    defer {
                        try? FileManager.default.removeItem(at: dlDir)
                    }

                    do {
                    while true {
                        try await gate(phaseBefore: "流水线拉取中", current: pulledCount, total: pullTotal) {
                            await flushAckBuffer()
                        }

                        let batch = try await withRetry(maxRetries: settings.maxRetries, label: "获取拉取批次") {
                            try await api.pullBatch(
                                deviceId: settings.deviceId,
                                limit: settings.pullBatchSize,
                                cursorTakenAt: cursorTakenAt,
                                cursorAssetId: cursorAssetId,
                                selectedAlbums: selectedAlbumList
                            )
                        }
                        if batch.items.isEmpty { break }

                        // Download & prepare all items in this batch concurrently, indexed by original ASC order
                        var downloadedByIndex: [Int: Result<(DownloadedFileResult, PreparedPullFile), Error>] = [:]
                        try await withThrowingTaskGroup(of: (Int, Result<(DownloadedFileResult, PreparedPullFile), Error>).self) { group in
                            for (idx, asset) in batch.items.enumerated() {
                                group.addTask {
                                    try await dlSem.withPermit {
                                        try await self.controller.checkGate()
                                        let rawExt = URL(fileURLWithPath: asset.originalFilename).pathExtension
                                        let extPart = rawExt.isEmpty ? "bin" : rawExt
                                        let targetURL = dlDir.appendingPathComponent("\(asset.immichAssetId).\(extPart)")
                                        do {
                                            let dl = try await self.withRetry(maxRetries: settings.maxRetries, label: "下载 \(asset.originalFilename)") {
                                                try await api.downloadToTempFile(
                                                    assetId: asset.immichAssetId,
                                                    patchExif: asset.livePhotoVideoId == nil && settings.patchExifForNonExifJpeg,
                                                    targetURL: targetURL,
                                                    expectedRawSha1: asset.rawSha1,
                                                    onBytesTransferred: { delta in
                                                        Task { await recordBytes(delta) }
                                                    }
                                                )
                                            }
                                            var prepared = await repo.preparePulledImageIfNeeded(
                                                item: asset,
                                                downloadedURL: dl.fileURL,
                                                downloadedSha1: dl.sha1Hex,
                                                downloadedSize: dl.fileSize,
                                                alreadyExifPatched: dl.exifPatched,
                                                patchExif: asset.livePhotoVideoId == nil && settings.patchExifForNonExifJpeg,
                                                fetchServerPreview: {
                                                    await api.fetchThumbnailBytes(assetId: asset.immichAssetId, size: "preview")
                                                }
                                            )
                                            if let id = asset.livePhotoVideoId, !id.isEmpty {
                                                // Keep the original pair and identifiers intact for PhotoKit.
                                                let videoURL = dlDir.appendingPathComponent(UUID().uuidString + ".mov")
                                                let video = try await self.withRetry(maxRetries: settings.maxRetries, label: "下载实况视频") {
                                                    try await api.downloadToTempFile(assetId: id, patchExif: false, targetURL: videoURL)
                                                }
                                                prepared = PreparedPullFile(fileURL: dl.fileURL, filename: asset.originalFilename,
                                                    mimeType: asset.mimeType, sha1Hex: dl.sha1Hex, fileSize: dl.fileSize,
                                                    exifPatched: false, extOrExifRepaired: false, extraTempURLToDelete: nil,
                                                    pairedVideo: video.fileURL)
                                            }
                                            return (idx, .success((dl, prepared)))
                                        } catch is CancellationError {
                                            throw CancellationError()
                                        } catch {
                                            return (idx, .failure(error))
                                        }
                                    }
                                }
                            }

                            for try await (idx, result) in group {
                                downloadedByIndex[idx] = result
                            }
                        }

                        // Strictly insert into PhotoKit in ASC capture-time index order
                        var batchAlbumEntries: [(localId: String, albumName: String?)] = []
                        for (idx, asset) in batch.items.enumerated() {
                            try await gate(phaseBefore: "流水线拉取中", current: pulledCount, total: pullTotal) {
                                await flushAckBuffer()
                            }
                            guard let res = downloadedByIndex[idx] else { continue }
                            switch res {
                            case .failure(let err):
                                failedItems.append(FailedSyncItem(direction: "拉取", filename: asset.originalFilename, error: err.localizedDescription))
                                appendLog("❌ 拉取跳过（已防坏图落盘）：\(asset.originalFilename) - \(err.localizedDescription)")
                            case .success(let (dl, prepared)):
                                defer {
                                    if let video = prepared.pairedVideo { try? FileManager.default.removeItem(at: video) }
                                    if let extra = prepared.extraTempURLToDelete {
                                        try? FileManager.default.removeItem(at: extra)
                                    }
                                    try? FileManager.default.removeItem(at: dl.fileURL)
                                }
                                do {
                                    let inserted = try await repo.insertPulledAsset(item: asset, prepared: prepared)
                                    if prepared.extOrExifRepaired {
                                        extOrExifRepairedTotal += 1
                                    }
                                    batchAlbumEntries.append((inserted.localId, asset.albumName))
                                    ackBuffer.append(
                                        AckPulledItemDto(
                                            immichAssetId: asset.immichAssetId,
                                            localId: inserted.localId,
                                            localSha1: prepared.sha1Hex,
                                            fileSize: prepared.fileSize,
                                            modifiedAt: inserted.actualModifiedAtSeconds,
                                            exifPatched: prepared.exifPatched
                                        )
                                    )
                                    if let row = ackBuffer.last {
                                        try JSONEncoder().encode(row).write(to: ackFile(pendingFolder, row), options: .atomic)
                                    }
                                    lastAckedTakenAt = asset.canonicalTakenAt
                                    lastAckedAssetId = asset.immichAssetId
                                    pulledCount += 1
                                    updateProgress(phase: "流水线拉取中", current: pulledCount, total: max(pullTotal, pulledCount))

                                    if ackBuffer.count >= 15 {
                                        await flushAckBuffer()
                                    }
                                } catch {
                                    failedItems.append(FailedSyncItem(direction: "入库", filename: prepared.filename, error: error.localizedDescription))
                                    appendLog("❌ 写入相册失败：\(prepared.filename) - \(error.localizedDescription)")
                                }
                            }
                        }

                        if !batchAlbumEntries.isEmpty {
                            await repo.addAssetsToAlbumsBatch(
                                entries: batchAlbumEntries,
                                defaultAlbumName: settings.defaultUnassignedAlbum
                            )
                        }

                        await flushAckBuffer()
                        cursorTakenAt = batch.nextCursorTakenAt
                        cursorAssetId = batch.nextCursorAssetId
                        if ackBuffer.isEmpty { appendLog("✓ 已按拍摄时间升序入库并归册确认：\(pulledCount) 项") }

                        if !batch.hasMore { break }
                    }

                    } catch {
                        await flushAckBuffer()
                        throw error
                    }
                    await flushAckBuffer()
                    if !ackBuffer.isEmpty {
                        throw NSError(domain: "Sync", code: 1, userInfo: [NSLocalizedDescriptionKey: "存在未确认的落盘项，请重新对账"])
                    }
                    if extOrExifRepairedTotal > 0 {
                        appendLog("🔧 魔数扩展名 / 缺失 EXIF 拍摄时间修补：\(extOrExifRepairedTotal) 项")
                    }
                }
            } else {
                appendLog("⏭️ 已按选择跳过拉取阶段")
            }

            let totalBytes = await speedTracker.resetSpeed()
            progress.bytesTransferred = totalBytes
            progress.speedBytesPerSec = 0
            let failSuffix = failedItems.isEmpty ? "" : " / 失败 \(failedItems.count)（已跳过保护）"
            let summary = "🎉 同步完成！上传 \(uploadedCount) / 秒传 \(linkedCount) / 拉取 \(pulledCount) / 留存 \(archivedCount)\(failSuffix)"
            appendLog(summary)
            let doneTotal = pulledCount + uploadedCount
            updateProgress(phase: summary, current: doneTotal, total: doneTotal, state: .completed)
        } catch is CancellationError {
            let totalBytes = await speedTracker.resetSpeed()
            progress.bytesTransferred = totalBytes
            progress.speedBytesPerSec = 0
            appendLog("🛑 同步已手动停止（请检查日志中是否存在未确认项）")
            updateProgress(phase: "已停止（已完成项已安全保存）", current: progress.current, total: progress.total, state: .cancelled)
        } catch {
            let totalBytes = await speedTracker.resetSpeed()
            progress.bytesTransferred = totalBytes
            progress.speedBytesPerSec = 0
            appendLog("❌ 同步出错：\(error.localizedDescription)")
            updateProgress(phase: "同步出错：\(error.localizedDescription)", current: progress.current, total: progress.total, state: .failed)
        }
    }
}

private extension Array {
    var sizeString: String { "\(count) 张" }
}
