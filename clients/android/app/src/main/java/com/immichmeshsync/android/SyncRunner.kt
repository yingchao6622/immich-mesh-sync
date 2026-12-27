package com.immichmeshsync.android

import android.content.Context
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.security.MessageDigest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.io.File
import java.util.Collections
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

enum class SyncRunState(val label: String) {
    IDLE("待机"),
    SCANNING("扫描中"),
    RUNNING("同步中"),
    PAUSING("正在暂停"),
    PAUSED("已暂停"),
    COMPLETED("已完成"),
    CANCELLED("已停止"),
    FAILED("出错"),
}

data class HashCheckSummary(
    val totalLocal: Int,
    val checkedCount: Int,
    val linkedCount: Int,
    val needUploadCount: Int,
    val needPullCount: Long,
    val failedCount: Int,
)

data class SyncOptions(
    val enableUpload: Boolean = true,
    val enablePull: Boolean = true,
    val enableArchiveDeletes: Boolean = true,
    /** null = pull all cloud albums; non-null = pull only selected album names (null element = unassigned). */
    val selectedPullAlbums: Set<String?>? = null,
    /** null = upload all local albums; non-null = upload only selected local bucket names (null element = unassigned). */
    val selectedUploadAlbums: Set<String?>? = null,
)

data class LocalAlbumSummary(
    val albumName: String?,
    val count: Int,
    val totalBytes: Long,
    val coverUri: android.net.Uri? = null,
    val items: List<LocalMediaItem> = emptyList(),
)

data class SyncPlan(
    val localItems: List<LocalMediaItem>,
    val localById: Map<String, LocalMediaItem>,
    val availableStorageBytes: Long,
    val manifest: ManifestResponse,
    val uploadCandidates: List<LocalMediaItem>,
    val uploadCandidateBytes: Long,
    val uploadAlbums: List<LocalAlbumSummary>,
    val pullPreviewItems: List<PullAssetItemDto>,
    val scannedAtMillis: Long = System.currentTimeMillis(),
)

data class FailedSyncItem(
    val direction: String,
    val filename: String,
    val error: String,
)

data class SyncProgress(
    val runState: SyncRunState = SyncRunState.IDLE,
    val phase: String = "就绪",
    val current: Int = 0,
    val total: Int = 0,
    val bytesTransferred: Long = 0L,
    val speedBytesPerSec: Double = 0.0,
    val uploadedCount: Int = 0,
    val linkedCount: Int = 0,
    val pulledCount: Int = 0,
    val archivedCount: Int = 0,
    val failedItems: List<FailedSyncItem> = emptyList(),
)

class SyncController {
    private val _paused = MutableStateFlow(false)
    private val cancelled = AtomicBoolean(false)

    val isPaused: StateFlow<Boolean> = _paused.asStateFlow()

    fun reset() {
        cancelled.set(false)
        _paused.value = false
    }

    fun pause() {
        _paused.value = true
    }

    fun resume() {
        _paused.value = false
    }

    @Volatile var activeApi: CoordinatorApi? = null
    fun cancel() {
        cancelled.set(true)
        activeApi?.cancelTransfers()
        _paused.value = false
    }

    fun isCancelled(): Boolean = cancelled.get()

    suspend fun checkPauseOrCancel(
        onEnterPause: (suspend () -> Unit)? = null,
        onResume: (() -> Unit)? = null,
    ) {
        if (cancelled.get()) throw CancellationException("用户已停止同步")
        if (_paused.value) {
            onEnterPause?.invoke()
            _paused.first { !it || cancelled.get() }
            if (cancelled.get()) throw CancellationException("用户已停止同步")
            onResume?.invoke()
        }
    }
}

class SyncRunner(
    private val context: Context,
    private val gallery: GalleryRepository,
) {
    private val _progress = MutableStateFlow(SyncProgress())
    val progress: StateFlow<SyncProgress> = _progress.asStateFlow()

    val controller = SyncController()

    // This journal is private to the app, server and device. It never contains a bearer token.
    private fun journal(settings: SyncSettings): android.content.SharedPreferences {
        val scope = settings.serverUrl.trim().trimEnd('/') + "\n" + settings.deviceId
        val digest = MessageDigest.getInstance("SHA-256").digest(scope.toByteArray())
            .joinToString("") { "%02x".format(it) }
        return context.getSharedPreferences("pull-ack-$digest", Context.MODE_PRIVATE)
    }

    private suspend fun recoverAcks(
        settings: SyncSettings,
        api: CoordinatorApi,
        local: Map<String, LocalMediaItem>,
        onLog: (String) -> Unit,
    ) {
        val pending = journal(settings)
        val items = pending.all.values.mapNotNull { value ->
            (value as? String)?.let { Json.decodeFromString<AckPulledItemDto>(it) }
        }
        for (chunk in items.chunked(30)) {
            val valid = chunk.filter { row ->
                controller.checkPauseOrCancel()
                val item = local[row.localId]
                item != null && item.fileSize == row.fileSize &&
                    gallery.computeSha1Hex(item.contentUri).equals(row.localSha1, ignoreCase = true)
            }
            if (valid.isNotEmpty()) {
                val result = withRetry(settings.maxRetries, "恢复落盘确认", onLog) {
                    api.ackPulled(AckPulledRequest(settings.deviceId, valid, null, null))
                }
                check(result.acknowledged == valid.size) { "落盘确认数量不一致" }
            }
            // Stale entries go through normal manifest comparison instead of replaying a reused ID.
            val edit = pending.edit()
            chunk.forEach { edit.remove(it.localId) }
            check(edit.commit()) { "清理落盘确认记录失败" }
            onLog("已补报 " + valid.size + " 项，跳过已变化或不可见的 " + (chunk.size - valid.size) + " 项")
        }
    }

    private class SpeedTracker(
        private val onUpdate: (totalBytes: Long, speedBps: Double) -> Unit,
    ) {
        private val totalBytes = AtomicLong(0L)
        private val windowBytes = AtomicLong(0L)
        private val lastSampleMs = AtomicLong(System.currentTimeMillis())

        fun add(delta: Long) {
            val total = totalBytes.addAndGet(delta)
            windowBytes.addAndGet(delta)
            val now = System.currentTimeMillis()
            val prev = lastSampleMs.get()
            val elapsedMs = now - prev
            if (elapsedMs >= 500L && lastSampleMs.compareAndSet(prev, now)) {
                val wb = windowBytes.getAndSet(0L)
                val speed = wb * 1000.0 / elapsedMs.toDouble()
                onUpdate(total, speed)
            }
        }

        fun resetSpeed() {
            windowBytes.set(0L)
            lastSampleMs.set(System.currentTimeMillis())
            onUpdate(totalBytes.get(), 0.0)
        }
    }

    private fun isNonRetryableError(t: Throwable): Boolean {
        val msg = t.message ?: return false
        return NON_RETRYABLE_HTTP_REGEX.containsMatchIn(msg)
    }

    private suspend fun <T> withRetry(
        maxRetries: Int,
        label: String,
        onLog: (String) -> Unit,
        block: suspend () -> T,
    ): T {
        var attempt = 0
        while (true) {
            controller.checkPauseOrCancel()
            try {
                return block()
            } catch (ce: CancellationException) {
                throw ce
            } catch (t: Throwable) {
                if (isNonRetryableError(t) || attempt >= maxRetries) throw t
                attempt++
                val expMs = minOf(15_000L, 1000L shl (attempt - 1).coerceAtMost(4))
                val jitterMs = kotlin.random.Random.nextLong(0L, 400L)
                val backoffMs = expMs + jitterMs
                onLog("⚠️ $label 失败（第 $attempt/$maxRetries 次重试，${String.format("%.1f", backoffMs / 1000.0)}s 后）：${t.message}")
                delay(backoffMs)
            }
        }
    }

    private val NON_RETRYABLE_HTTP_REGEX = Regex("""\bHTTP\s+(400|401|403|404|405|409|413|422)\b|\((400|401|403|404|405|409|413|422)\)""")

    /**
     * Preview registers the device, recovers verified pending receipts and computes a manifest diff,
     * and previews the first 30 missing pull assets without modifying anything.
     */
    suspend fun scanAndPreview(
        settings: SyncSettings,
        onLog: (String) -> Unit,
    ): SyncPlan = withContext(Dispatchers.IO) {
        controller.reset()
        _progress.value = SyncProgress(
            runState = SyncRunState.SCANNING,
            phase = "正在扫描本机相册并生成预览...",
        )

        val api = CoordinatorApi(
            baseUrl = settings.serverUrl.trim(),
            token = settings.syncToken.trim(),
            maxConcurrency = settings.maxNetworkConcurrency,
        ).also { controller.activeApi = it }

        try {
            onLog("🔍 注册设备并连接协调服务...")
            api.registerDevice(
                RegisterDeviceRequest(
                    deviceId = settings.deviceId,
                    platform = "android",
                    deviceName = settings.deviceName.trim(),
                )
            )

            onLog("🔍 扫描本机相册轻量清单...")
            val localItems = gallery.scanAllMedia()
            val localById = localItems.associateBy { it.localId }
            val availBytes = gallery.availableStorageBytes()
            onLog("扫描完成：本机 ${localItems.size} 项，可用空间 ${formatBytes(availBytes)}")

            val complete = gallery.scanComplete && gallery.hasFullAccess() && localItems.isNotEmpty()
            if (!complete) onLog("⚠️ 权限或扫描不完整，本次禁止删除传播")
            if (complete) {
                recoverAcks(settings, api, localById, onLog)
            }
            val manifest = api.submitManifestGzip(
                ManifestRequest(
                    scanComplete = complete,
                    deviceId = settings.deviceId,
                    availableStorageBytes = availBytes,
                    items = localItems.map {
                        ManifestItemDto(
                            localId = it.localId,
                            fileSize = it.fileSize,
                            modifiedAt = it.modifiedAtSeconds,
                            takenAt = it.takenAtSeconds,
                        )
                    },
                )
            )

            val uploadCandidates = manifest.needHashLocalIds.mapNotNull { localById[it] }
            val uploadBytes = uploadCandidates.sumOf { it.fileSize }
            val uploadAlbums = uploadCandidates
                .groupBy { it.bucketName?.trim()?.ifEmpty { null } }
                .map { (name, list) ->
                    val sortedNewest = list.sortedByDescending { it.takenAtSeconds }
                    LocalAlbumSummary(
                        albumName = name,
                        count = sortedNewest.size,
                        totalBytes = sortedNewest.sumOf { it.fileSize },
                        coverUri = sortedNewest.firstOrNull()?.contentUri,
                        items = sortedNewest,
                    )
                }
                .sortedByDescending { it.count }

            val pullPreview = if (manifest.pullSummary.missingCount > 0) {
                api.pullBatch(settings.deviceId, limit = 30).items
            } else {
                emptyList()
            }

            val plan = SyncPlan(
                localItems = localItems,
                localById = localById,
                availableStorageBytes = availBytes,
                manifest = manifest,
                uploadCandidates = uploadCandidates,
                uploadCandidateBytes = uploadBytes,
                uploadAlbums = uploadAlbums,
                pullPreviewItems = pullPreview,
            )

            onLog(
                "📋 预览就绪：待查重/上传 ${uploadCandidates.size} 项（${formatBytes(uploadBytes)}），" +
                    "待拉取 ${manifest.pullSummary.missingCount} 项 / ${manifest.pullSummary.albums.size} 个云端相册" +
                    "（${formatBytes(manifest.pullSummary.missingTotalBytes)}），" +
                    "本机已删 ${manifest.deletedCandidates.size} 项"
            )
            _progress.value = SyncProgress(
                runState = SyncRunState.IDLE,
                phase = "预览已就绪，请确认后开始同步",
            )
            plan
        } catch (t: Throwable) {
            _progress.update {
                it.copy(
                    runState = SyncRunState.FAILED,
                    phase = "扫描失败：${t.message}",
                )
            }
            throw t
        } finally {
            controller.activeApi = null
        }
    }

    /**
     * Immich-backup-style pre-check: computes local raw + payload SHA-1 for unlinked items and calls
     * `POST /api/v1/assets/check-hashes` to link everything already in the cloud WITHOUT uploading
     * or downloading any media, then refreshes the manifest diff so remaining upload/pull counts are exact.
     */
    suspend fun checkLocalDuplicatesOnly(
        settings: SyncSettings,
        existingPlan: SyncPlan?,
        onLog: (String) -> Unit,
    ): Pair<SyncPlan, HashCheckSummary> = withContext(Dispatchers.IO) {
        val basePlan = existingPlan ?: scanAndPreview(settings, onLog)
        controller.reset()
        _progress.value = SyncProgress(
            runState = SyncRunState.SCANNING,
            phase = "正在本地计算哈希并与云端查重...",
        )

        val api = CoordinatorApi(
            baseUrl = settings.serverUrl.trim(),
            token = settings.syncToken.trim(),
            maxConcurrency = settings.maxNetworkConcurrency,
        ).also { controller.activeApi = it }

        try {
            val needHash = basePlan.uploadCandidates
            val hashTotal = needHash.size
            val linkedCounter = AtomicInteger(0)
            val missingCounter = AtomicInteger(0)
            val failedCounter = AtomicInteger(0)

            if (hashTotal > 0) {
                val hashedDone = AtomicInteger(0)
                // ImageHashes uses a fixed 64 KiB streaming buffer (256 KiB for raw SHA-1), so
                // threads don't need a 192 MiB heap reservation each.
                val effectiveThreads = settings.hashConcurrency.coerceIn(1, 12)
                val hashSem = Semaphore(effectiveThreads)
                onLog("🔎 开始本地查重对账：${hashTotal} 项（${effectiveThreads} 线程流式 SHA-1，不上传不下载）...")
                _progress.update {
                    it.copy(
                        runState = SyncRunState.RUNNING,
                        phase = "本地查重中（不上传/不下载）",
                        current = 0,
                        total = hashTotal,
                    )
                }

                for (chunk in needHash.chunked(200)) {
                    controller.checkPauseOrCancel()
                    val hashResults = coroutineScope {
                        chunk.map { item ->
                            async(Dispatchers.IO) {
                                hashSem.withPermit {
                                    controller.checkPauseOrCancel()
                                    try {
                                        val (sha1, payloadSha1) = gallery.computeRawAndPayloadSha1(item)
                                        val done = hashedDone.incrementAndGet()
                                        if (done % 10 == 0 || done == hashTotal) {
                                            _progress.update {
                                                it.copy(
                                                    phase = "本地查重中（已匹配 ${linkedCounter.get()} 项）",
                                                    current = done,
                                                    total = hashTotal,
                                                )
                                            }
                                        }
                                        HashCheckItemDto(
                                            localId = item.localId,
                                            sha1 = sha1,
                                            payloadSha1 = payloadSha1,
                                            fileSize = item.fileSize,
                                            modifiedAt = item.modifiedAtSeconds,
                                        )
                                    } catch (ce: CancellationException) {
                                        throw ce
                                    } catch (t: Throwable) {
                                        failedCounter.incrementAndGet()
                                        hashedDone.incrementAndGet()
                                        onLog("⚠️ 哈希读取失败（${item.displayName}）：${t.message}")
                                        null
                                    }
                                }
                            }
                        }.awaitAll().filterNotNull()
                    }

                    if (hashResults.isNotEmpty()) {
                        val chk = withRetry(settings.maxRetries, "批量哈希查重", onLog) {
                            api.checkHashes(settings.deviceId, hashResults)
                        }
                        val missingCount = chk.missingLocalIds.size
                        missingCounter.addAndGet(missingCount)
                        linkedCounter.addAndGet(hashResults.size - missingCount)
                    }
                }
            } else if (basePlan.localItems.isEmpty()) {
                onLog("⚠️ 未读取到任何本机照片，请先到「设置」授予完整照片与视频权限后再查重")
            } else {
                onLog("✅ 所有本机照片均已与云端建立映射，无需重复查重")
            }

            // Re-submit lightweight manifest so pullSummary reflects the newly linked items immediately.
            val complete = gallery.scanComplete && gallery.hasFullAccess() && basePlan.localItems.isNotEmpty()
            val refreshedManifest = api.submitManifestGzip(
                ManifestRequest(
                    scanComplete = complete,
                    deviceId = settings.deviceId,
                    availableStorageBytes = basePlan.availableStorageBytes,
                    items = basePlan.localItems.map {
                        ManifestItemDto(
                            localId = it.localId,
                            fileSize = it.fileSize,
                            modifiedAt = it.modifiedAtSeconds,
                            takenAt = it.takenAtSeconds,
                        )
                    },
                )
            )

            val remainUploads = refreshedManifest.needHashLocalIds.mapNotNull { basePlan.localById[it] }
            val remainBytes = remainUploads.sumOf { it.fileSize }
            val remainAlbums = remainUploads
                .groupBy { it.bucketName?.trim()?.ifEmpty { null } }
                .map { (name, list) ->
                    val sortedNewest = list.sortedByDescending { it.takenAtSeconds }
                    LocalAlbumSummary(
                        albumName = name,
                        count = sortedNewest.size,
                        totalBytes = sortedNewest.sumOf { it.fileSize },
                        coverUri = sortedNewest.firstOrNull()?.contentUri,
                        items = sortedNewest,
                    )
                }
                .sortedByDescending { it.count }

            val pullPreview = if (refreshedManifest.pullSummary.missingCount > 0) {
                api.pullBatch(settings.deviceId, limit = 30).items
            } else {
                emptyList()
            }

            val updatedPlan = basePlan.copy(
                manifest = refreshedManifest,
                uploadCandidates = remainUploads,
                uploadCandidateBytes = remainBytes,
                uploadAlbums = remainAlbums,
                pullPreviewItems = pullPreview,
            )

            val summary = HashCheckSummary(
                totalLocal = basePlan.localItems.size,
                checkedCount = hashTotal,
                linkedCount = linkedCounter.get(),
                needUploadCount = remainUploads.size,
                needPullCount = refreshedManifest.pullSummary.missingCount,
                failedCount = failedCounter.get(),
            )
            onLog(
                "✅ 查重完成：云端新匹配 ${summary.linkedCount} 项（免传免拉）· " +
                    "真正待上传 ${summary.needUploadCount} 项 · 真正待拉取 ${summary.needPullCount} 项" +
                    if (summary.failedCount > 0) " · 读取失败 ${summary.failedCount} 项" else ""
            )
            _progress.value = SyncProgress(
                runState = SyncRunState.COMPLETED,
                phase = "查重完成：已匹配 ${summary.linkedCount} 项，待传 ${summary.needUploadCount} / 待拉 ${summary.needPullCount}",
                current = hashTotal,
                total = hashTotal,
            )
            updatedPlan to summary
        } catch (t: Throwable) {
            _progress.update {
                it.copy(
                    runState = SyncRunState.FAILED,
                    phase = "查重失败：${t.message}",
                )
            }
            throw t
        } finally {
            controller.activeApi = null
        }
    }

    /**
     * Executes sync using either a precomputed [existingPlan] or a fresh scan, honoring
     * user-selected [options], concurrency [settings], pause/resume [controller],
     * per-file retries, download integrity verification, and frequent ack checkpoints.
     */
    suspend fun executeSync(
        settings: SyncSettings,
        options: SyncOptions,
        existingPlan: SyncPlan?,
        onLog: (String) -> Unit,
        onConfirmDeletes: suspend (candidates: List<DeletedCandidateDto>, reason: String?) -> Boolean,
    ) = withContext(Dispatchers.IO) {
        val plan = existingPlan ?: scanAndPreview(settings, onLog)
        controller.reset()

        val api = CoordinatorApi(
            baseUrl = settings.serverUrl.trim(),
            token = settings.syncToken.trim(),
            maxConcurrency = settings.maxNetworkConcurrency,
        ).also { controller.activeApi = it }
        val failedList = Collections.synchronizedList(mutableListOf<FailedSyncItem>())
        val uploadedCounter = AtomicInteger(0)
        val linkedCounter = AtomicInteger(0)
        val pulledCounter = AtomicInteger(0)
        val archivedCounter = AtomicInteger(0)

        val speedTracker = SpeedTracker { totalBytes, speedBps ->
            _progress.update {
                it.copy(bytesTransferred = totalBytes, speedBytesPerSec = speedBps)
            }
        }

        fun updateProgress(phase: String, current: Int, total: Int, state: SyncRunState = SyncRunState.RUNNING) {
            _progress.update {
                it.copy(
                    runState = state,
                    phase = phase,
                    current = current,
                    total = total,
                    uploadedCount = uploadedCounter.get(),
                    linkedCount = linkedCounter.get(),
                    pulledCount = pulledCounter.get(),
                    archivedCount = archivedCounter.get(),
                    failedItems = failedList.toList(),
                )
            }
        }

        suspend fun gate(phaseBefore: String, current: Int, total: Int, onPauseFlush: (suspend () -> Unit)? = null) {
            controller.checkPauseOrCancel(
                onEnterPause = {
                    speedTracker.resetSpeed()
                    onPauseFlush?.invoke()
                    onLog("⏸️ 同步已暂停，进度已安全保存")
                    updateProgress("已暂停（点击继续恢复）", current, total, SyncRunState.PAUSED)
                },
                onResume = {
                    onLog("▶️ 同步已继续")
                    updateProgress(phaseBefore, current, total, SyncRunState.RUNNING)
                },
            )
        }

        try {
            updateProgress("准备同步...", 0, 0, SyncRunState.RUNNING)

            if (plan.manifest.restoredFromRetentionCount > 0) {
                onLog("♻️ 检测到 ${plan.manifest.restoredFromRetentionCount} 张照片已在 Immich Web 恢复")
            }

            if (plan.manifest.pendingLocalCleanup.isNotEmpty()) {
                onLog("ℹ️ 提示：有 ${plan.manifest.pendingLocalCleanup.size} 张本机照片已在其他设备移入留存区")
            }

            // 1. Multi-threaded SHA-1 (+ EXIF-stripped payload SHA-1) dedup check FIRST.
            // Must run before confirmDeletes so files moved/re-indexed under a new localId
            // get linked to their cloud asset and are never falsely archived as deleted!
            val hasDeleteCandidates = options.enableArchiveDeletes &&
                plan.manifest.manifestId != null &&
                gallery.hasFullAccess() &&
                plan.manifest.deletedCandidates.isNotEmpty()
            val selectedUploadSet = options.selectedUploadAlbums
            val needHash = when {
                hasDeleteCandidates -> plan.uploadCandidates
                options.enableUpload && selectedUploadSet == null -> plan.uploadCandidates
                options.enableUpload -> plan.uploadCandidates.filter { item ->
                    val key = item.bucketName?.trim()?.ifEmpty { null }
                    key in selectedUploadSet!!
                }
                else -> emptyList()
            }

            val toUpload = mutableListOf<LocalMediaItem>()
            if (needHash.isNotEmpty()) {
                val hashTotal = needHash.size
                val hashedDone = AtomicInteger(0)
                val effectiveHashThreads = settings.hashConcurrency.coerceIn(1, 12)
                val hashSem = Semaphore(effectiveHashThreads)
                onLog("⚡ 使用 ${effectiveHashThreads} 线程计算 ${hashTotal} 项流式 SHA-1（含去 EXIF 图像流指纹）并查重...")
                updateProgress("多线程计算 SHA-1（${effectiveHashThreads}线程）", 0, hashTotal)

                for (chunk in needHash.chunked(200)) {
                    gate("多线程计算 SHA-1", hashedDone.get(), hashTotal)

                    val hashResults = coroutineScope {
                        chunk.map { item ->
                            async(Dispatchers.IO) {
                                hashSem.withPermit {
                                    gate("多线程计算 SHA-1", hashedDone.get(), hashTotal)
                                    try {
                                        val (sha1, payloadSha1) = gallery.computeRawAndPayloadSha1(item)
                                        val done = hashedDone.incrementAndGet()
                                        if (done % 10 == 0 || done == hashTotal) {
                                            updateProgress("多线程计算 SHA-1", done, hashTotal)
                                        }
                                        item to HashCheckItemDto(
                                            localId = item.localId,
                                            sha1 = sha1,
                                            payloadSha1 = payloadSha1,
                                            fileSize = item.fileSize,
                                            modifiedAt = item.modifiedAtSeconds,
                                        )
                                    } catch (ce: CancellationException) {
                                        throw ce
                                    } catch (t: Throwable) {
                                        failedList.add(FailedSyncItem("哈希", item.displayName, t.message ?: "读取失败"))
                                        hashedDone.incrementAndGet()
                                        null
                                    }
                                }
                            }
                        }.awaitAll().filterNotNull()
                    }

                    if (hashResults.isNotEmpty()) {
                        val chk = withRetry(settings.maxRetries, "批量哈希查重", onLog) {
                            api.checkHashes(settings.deviceId, hashResults.map { it.second })
                        }
                        val missingSet = chk.missingLocalIds.toHashSet()
                        val linkedInChunk = hashResults.size - missingSet.size
                        if (linkedInChunk > 0) {
                            linkedCounter.addAndGet(linkedInChunk)
                        }
                        if (options.enableUpload) {
                            for ((item, _) in hashResults) {
                                if (item.localId in missingSet) {
                                    val key = item.bucketName?.trim()?.ifEmpty { null }
                                    if (selectedUploadSet == null || key in selectedUploadSet) {
                                        toUpload.add(item)
                                    }
                                }
                            }
                        }
                    }
                }
            } else if (options.enableUpload && plan.uploadCandidates.isNotEmpty()) {
                onLog("⏭️ 未勾选任何本机待上传相册，跳过上传阶段")
            }

            // 2. Archive confirmed local deletions AFTER hash linking (refresh manifest if any
            //    moved/re-indexed files were just linked so they are excluded from deletion!).
            if (hasDeleteCandidates) {
                val activeManifest = if (linkedCounter.get() > 0) {
                    val complete = gallery.scanComplete && gallery.hasFullAccess() && plan.localItems.isNotEmpty()
                    api.submitManifestGzip(
                        ManifestRequest(
                            scanComplete = complete,
                            deviceId = settings.deviceId,
                            availableStorageBytes = plan.availableStorageBytes,
                            items = plan.localItems.map {
                                ManifestItemDto(
                                    localId = it.localId,
                                    fileSize = it.fileSize,
                                    modifiedAt = it.modifiedAtSeconds,
                                    takenAt = it.takenAtSeconds,
                                )
                            },
                        )
                    )
                } else {
                    plan.manifest
                }
                val activeManifestId = activeManifest.manifestId
                if (activeManifestId != null && activeManifest.deletedCandidates.isNotEmpty()) {
                    gate("处理删除留存", 0, activeManifest.deletedCandidates.size)
                    val proceed = if (activeManifest.requiresDeleteConfirm) {
                        onLog("⚠️ 触发删除熔断（${activeManifest.deletedCandidates.size} 张），等待确认...")
                        onConfirmDeletes(activeManifest.deletedCandidates, activeManifest.deleteConfirmReason)
                    } else {
                        true
                    }
                    if (proceed) {
                        val res = withRetry(settings.maxRetries, "归档留存", onLog) {
                            api.confirmDeletes(
                                settings.deviceId,
                                activeManifest.deletedCandidates.map { it.localId },
                                activeManifestId,
                            )
                        }
                        archivedCounter.set(res.archivedCount)
                        onLog("📦 已将 ${res.archivedCount} 张本地删除照片移入 Immich 留存相册")
                    } else {
                        onLog("⏭️ 已跳过本次删除归档确认")
                    }
                } else if (linkedCounter.get() > 0) {
                    onLog("🛡️ 检测到本地移动/重建索引的照片已重新关联，跳过误归档")
                }
            }

            // 3. Two-lane concurrent upload for genuinely missing local files
            if (options.enableUpload && toUpload.isNotEmpty()) {
                if (true) {
                    val threshold = settings.largeFileThresholdBytes
                    val smallFiles = toUpload.filter { it.fileSize < threshold }
                    val largeFiles = toUpload.filter { it.fileSize >= threshold }
                    val uploadTotal = toUpload.size
                    val uploadDone = AtomicInteger(0)

                    onLog(
                        "🚀 开始高并发双车道上传：小文件 ${smallFiles.size} 个（${settings.smallUploadConcurrency}并发），" +
                            "大视频 ${largeFiles.size} 个（${settings.largeUploadConcurrency}并发），" +
                            "已秒传关联 ${linkedCounter.get()} 个"
                    )
                    updateProgress("并发上传中", 0, uploadTotal)

                    val smallSem = Semaphore(settings.smallUploadConcurrency.coerceIn(2, 16))
                    val largeSem = Semaphore(settings.largeUploadConcurrency.coerceIn(1, 4))

                    coroutineScope {
                        val smallJobs = smallFiles.map { item ->
                            async(Dispatchers.IO) {
                                smallSem.withPermit {
                                    gate("并发上传中", uploadDone.get(), uploadTotal)
                                    try {
                                        withRetry(settings.maxRetries, "上传 ${item.displayName}", onLog) {
                                            api.uploadStreaming(
                                                resolver = context.contentResolver,
                                                deviceId = settings.deviceId,
                                                item = item,
                                                syncAlbumName = settings.syncAlbumsOnUpload,
                                                onBytesTransferred = { speedTracker.add(it) },
                                            )
                                        }
                                        uploadedCounter.incrementAndGet()
                                    } catch (ce: CancellationException) {
                                        throw ce
                                    } catch (t: Throwable) {
                                        failedList.add(FailedSyncItem("上传", item.displayName, t.message ?: "上传失败"))
                                        onLog("❌ 上传失败（已跳过）：${item.displayName} - ${t.message}")
                                    } finally {
                                        val done = uploadDone.incrementAndGet()
                                        updateProgress("并发上传中", done, uploadTotal)
                                    }
                                }
                            }
                        }

                        val largeJobs = largeFiles.map { big ->
                            async(Dispatchers.IO) {
                                largeSem.withPermit {
                                    gate("上传大视频", uploadDone.get(), uploadTotal)
                                    onLog("🎬 上传大文件：${big.displayName}（${formatBytes(big.fileSize)}）")
                                    try {
                                        withRetry(settings.maxRetries, "上传 ${big.displayName}", onLog) {
                                            api.uploadStreaming(
                                                resolver = context.contentResolver,
                                                deviceId = settings.deviceId,
                                                item = big,
                                                syncAlbumName = settings.syncAlbumsOnUpload,
                                                onBytesTransferred = { speedTracker.add(it) },
                                            )
                                        }
                                        uploadedCounter.incrementAndGet()
                                    } catch (ce: CancellationException) {
                                        throw ce
                                    } catch (t: Throwable) {
                                        failedList.add(FailedSyncItem("上传", big.displayName, t.message ?: "上传失败"))
                                        onLog("❌ 大文件上传失败（已跳过）：${big.displayName} - ${t.message}")
                                    } finally {
                                        val done = uploadDone.incrementAndGet()
                                        updateProgress("并发上传中", done, uploadTotal)
                                    }
                                }
                            }
                        }

                        (smallJobs + largeJobs).awaitAll()
                    }
                    onLog("✅ 上传阶段完成：成功 ${uploadedCounter.get()}，秒传 ${linkedCounter.get()}")
                } else {
                    onLog("⚡ 全部 ${linkedCounter.get()} 个新增文件均已秒传关联到 Immich 现有资产")
                }
                }
            } else if (!options.enableUpload) {
                onLog("⏭️ 已按选择跳过上传阶段")
            } else {
                onLog("✓ 无新增文件需要上传")
            }

            // 3. Pipelined Concurrent Download + Strictly Ordered ASC Write + Frequent Ack Checkpoints
            if (options.enablePull) {
                val allAlbumKeys = plan.manifest.pullSummary.albums.map { it.albumName }.toSet()
                val selectedSet = options.selectedPullAlbums
                val useAlbumFilter = selectedSet != null &&
                    plan.manifest.pullSummary.albums.isNotEmpty() &&
                    selectedSet != allAlbumKeys

                val targetMissingCount: Long
                val targetMissingBytes: Long
                if (useAlbumFilter) {
                    val matched = plan.manifest.pullSummary.albums.filter { it.albumName in selectedSet }
                    targetMissingCount = matched.sumOf { it.missingCount }
                    targetMissingBytes = matched.sumOf { it.missingBytes }
                } else {
                    targetMissingCount = plan.manifest.pullSummary.missingCount
                    targetMissingBytes = plan.manifest.pullSummary.missingTotalBytes
                }

                val storageOk = plan.availableStorageBytes >= targetMissingBytes
                if (useAlbumFilter && selectedSet.isEmpty()) {
                    onLog("⏭️ 未勾选任何云端相册，跳过拉取阶段")
                } else if (!storageOk) {
                    onLog(
                        "❌ 本机剩余空间不足！待拉取 $targetMissingCount 项" +
                            "（约 ${formatBytes(targetMissingBytes)}），已停止拉取"
                    )
                } else {
                    val pullTotal = targetMissingCount.toInt().coerceAtLeast(0)
                    val selectedList = if (useAlbumFilter) selectedSet.toList() else null
                    val filterDesc = if (selectedList != null) "，已选 ${selectedList.size} 个相册" else ""
                    val mtimeMode = if (gallery.hasAllFilesAccess()) {
                        "直写模式：精准保留文件原修改时间"
                    } else {
                        "Scoped Storage 兼容模式（建议先授予所有文件权限以保留原始 mtime）"
                    }
                    onLog(
                        "⬇️ 开始流水线升序拉取（预计 $pullTotal 项$filterDesc，${settings.downloadConcurrency} 并发下载，$mtimeMode）..."
                    )
                    updateProgress("流水线拉取中", 0, pullTotal)

                    val dlDir = File(context.cacheDir, "pull_tmp").apply { mkdirs() }
                    // Clean up any leftover .tmp files from prior crash/kill
                    dlDir.listFiles()?.forEach { it.delete() }

                    val dlSem = Semaphore(settings.downloadConcurrency.coerceIn(2, 16))
                    var cursorTakenAt: Long? = null
                    var cursorAssetId: String? = null
                    val pending = journal(settings)
                    val ackBuffer = mutableListOf<AckPulledItemDto>()
                    var lastAckedTakenAt: Long? = null
                    var lastAckedAssetId: String? = null
                    val heicRescuedLocal = AtomicInteger(0)
                    val heicRescuedServer = AtomicInteger(0)
                    val extOrExifRepairedCount = AtomicInteger(0)
                    val motionPhotosAssembled = AtomicInteger(0)

                    suspend fun flushAckBuffer() {
                        if (ackBuffer.isEmpty()) return
                        val toSend = ackBuffer.toList()
                        val ts = lastAckedTakenAt
                        val aid = lastAckedAssetId
                        withContext(NonCancellable) {
                            try {
                                val request = AckPulledRequest(
                                        deviceId = settings.deviceId,
                                        items = toSend,
                                        cursorTakenAt = ts,
                                        cursorAssetId = aid,
                                )
                                var retries = 0
                                while (true) {
                                    try {
                                        check(api.ackPulled(request).acknowledged == toSend.size) {
                                            "落盘确认数量不一致"
                                        }
                                        break
                                    } catch (e: java.io.IOException) {
                                        if (controller.isCancelled() || retries >= settings.maxRetries) throw e
                                        delay(500L shl retries++)
                                    }
                                }
                                val edit = pending.edit()
                                toSend.forEach { edit.remove(it.localId) }
                                check(edit.commit()) { "清理落盘确认记录失败" }
                                ackBuffer.clear()
                            } catch (t: Throwable) {
                                onLog("⚠️ 落盘确认失败，待下次完整扫描校验补报：${t.message}")
                            }
                        }
                    }

                    try {
                        while (true) {
                            gate("流水线拉取中", pulledCounter.get(), pullTotal) { flushAckBuffer() }

                            val batch = withRetry(settings.maxRetries, "获取拉取批次", onLog) {
                                api.pullBatch(
                                    deviceId = settings.deviceId,
                                    limit = settings.pullBatchSize,
                                    cursorTakenAt = cursorTakenAt,
                                    cursorAssetId = cursorAssetId,
                                    selectedAlbums = selectedList,
                                )
                            }
                            if (batch.items.isEmpty()) break

                            // Pipeline: launch all downloads + HEIC/EXIF/MotionPhoto prep concurrently,
                            // while awaiting and writing them to MediaStore strictly in ASC index order!
                            coroutineScope {
                                val deferreds = batch.items.map { asset ->
                                    async(Dispatchers.IO) {
                                        dlSem.withPermit {
                                            controller.checkPauseOrCancel()
                                            val tmpFile = File(dlDir, "${asset.immichAssetId}.tmp")
                                            val liveMp4Tmp = File(dlDir, "${asset.immichAssetId}_live.mp4")
                                            val result = runCatching {
                                                val dl = withRetry(settings.maxRetries, "下载 ${asset.originalFilename}", onLog) {
                                                    api.downloadToTempFile(
                                                        assetId = asset.immichAssetId,
                                                        patchExif = settings.patchExifForNonExifJpeg,
                                                        targetFile = tmpFile,
                                                        expectedRawSha1 = asset.rawSha1,
                                                        onBytesTransferred = { speedTracker.add(it) },
                                                    )
                                                }
                                                var prepared = gallery.preparePulledImageIfNeeded(
                                                    item = asset,
                                                    downloadedFile = dl.file,
                                                    downloadedSha1 = dl.sha1Hex,
                                                    alreadyExifPatched = dl.exifPatched,
                                                    patchExif = settings.patchExifForNonExifJpeg,
                                                    fetchServerHeicCompatJpgBytes = {
                                                        api.downloadHeicCompatJpgBytes(
                                                            assetId = asset.immichAssetId,
                                                            patchExif = settings.patchExifForNonExifJpeg,
                                                        )
                                                    },
                                                    fetchServerPreviewBytes = {
                                                        api.fetchThumbnailBytes(asset.immichAssetId, "preview")
                                                    },
                                                )
                                                val liveVidId = asset.livePhotoVideoId?.trim().orEmpty()
                                                if (!asset.mediaType.equals("VIDEO", ignoreCase = true) && liveVidId.isNotEmpty()) {
                                                    withRetry(settings.maxRetries, "下载实况伴生视频", onLog) {
                                                        check(api.downloadLiveVideoToFile(
                                                            videoAssetId = liveVidId,
                                                            targetFile = liveMp4Tmp,
                                                            onBytesTransferred = { speedTracker.add(it) },
                                                        )) { "实况伴生视频下载失败" }
                                                    }
                                                    prepared = gallery.assembleAndroidMotionPhotoIfApplicable(
                                                        item = asset,
                                                        prepared = prepared,
                                                        liveMp4File = liveMp4Tmp,
                                                    )
                                                    check(prepared.motionPhotoAssembled) { "动态照片合成失败，未写入静态副本" }
                                                    liveMp4Tmp.delete()
                                                }
                                                dl to prepared
                                            }.onFailure {
                                                liveMp4Tmp.delete()
                                            }
                                            asset to result
                                        }
                                    }
                                }

                                for (def in deferreds) {
                                    gate("流水线拉取中", pulledCounter.get(), pullTotal) { flushAckBuffer() }

                                    val (asset, dlResult) = def.await()
                                    val pair = dlResult.getOrNull()
                                    if (pair == null) {
                                        val err = dlResult.exceptionOrNull()
                                        if (err is CancellationException) throw err
                                        failedList.add(
                                            FailedSyncItem("拉取", asset.originalFilename, err?.message ?: "下载/校验失败")
                                        )
                                        onLog("❌ 拉取跳过（已防坏图落盘）：${asset.originalFilename} - ${err?.message}")
                                        continue
                                    }

                                    val (dl, prepared) = pair
                                    try {
                                        val inserted = gallery.insertPulledAsset(
                                            item = asset,
                                            downloadedFile = prepared.file,
                                            defaultAlbumName = settings.defaultUnassignedAlbum,
                                            overrideFilename = prepared.filename,
                                            overrideMimeType = prepared.mimeType,
                                        )
                                        if (prepared.heicRescued) {
                                            if (prepared.heicRescueSource == "local") {
                                                heicRescuedLocal.incrementAndGet()
                                            } else {
                                                heicRescuedServer.incrementAndGet()
                                            }
                                        }
                                        if (prepared.extOrExifRepaired) {
                                            extOrExifRepairedCount.incrementAndGet()
                                        }
                                        if (prepared.motionPhotoAssembled) {
                                            motionPhotosAssembled.incrementAndGet()
                                        }
                                        ackBuffer.add(
                                            AckPulledItemDto(
                                                immichAssetId = asset.immichAssetId,
                                                localId = inserted.localId,
                                                localSha1 = prepared.sha1Hex,
                                                fileSize = prepared.file.length(),
                                                modifiedAt = inserted.actualModifiedAtSeconds,
                                                exifPatched = prepared.exifPatched,
                                            )
                                        )
                                        check(pending.edit().putString(
                                            inserted.localId, Json.encodeToString(ackBuffer.last())
                                        ).commit()) { "落盘确认记录写入失败" }
                                        lastAckedTakenAt = asset.canonicalTakenAt
                                        lastAckedAssetId = asset.immichAssetId

                                        val pulledNow = pulledCounter.incrementAndGet()
                                        updateProgress("流水线拉取中", pulledNow, maxOf(pullTotal, pulledNow))

                                        if (ackBuffer.size >= 10) {
                                            flushAckBuffer()
                                        }
                                    } catch (t: Throwable) {
                                        failedList.add(
                                            FailedSyncItem("写盘", prepared.filename, t.message ?: "写入相册失败")
                                        )
                                        onLog("❌ 写入相册失败：${prepared.filename} - ${t.message}")
                                    } finally {
                                        prepared.extraTempFileToDelete?.delete()
                                        prepared.extraTempFilesToDelete.forEach { it.delete() }
                                        dl.file.delete()
                                    }
                                }
                            }

                            flushAckBuffer()
                            cursorTakenAt = batch.nextCursorTakenAt
                            cursorAssetId = batch.nextCursorAssetId
                            if (ackBuffer.isEmpty()) onLog("✓ 已按拍摄时间升序安全落盘并确认：${pulledCounter.get()} 项")

                            if (!batch.hasMore) break
                        }

                        val totalHeicRescued = heicRescuedLocal.get() + heicRescuedServer.get()
                        if (totalHeicRescued > 0) {
                            onLog(
                                "🛡️ HEIC 防打不开转 JPG：$totalHeicRescued 项（本地 ${heicRescuedLocal.get()} / 云端兜底 ${heicRescuedServer.get()}），正常相机 HEIC 已保留原图"
                            )
                        }
                        if (extOrExifRepairedCount.get() > 0) {
                            onLog("🔧 魔数扩展名 / 缺失 EXIF 拍摄时间修补：${extOrExifRepairedCount.get()} 项")
                        }
                        if (motionPhotosAssembled.get() > 0) {
                            onLog("🎬 实况动态照片（Motion Photo）无损合成：${motionPhotosAssembled.get()} 项")
                        }
                    } finally {
                        flushAckBuffer()
                        if (ackBuffer.isNotEmpty()) {
                            failedList.add(FailedSyncItem("确认", "拉取记录", "部分文件落盘后尚未得到服务端确认"))
                        }
                        dlDir.listFiles()?.forEach { it.delete() }
                    }
                }
            } else {
                onLog("⏭️ 已按选择跳过拉取阶段")
            }

            speedTracker.resetSpeed()
            val failCount = failedList.size
            val summary = "🎉 同步完成！上传 ${uploadedCounter.get()} / 秒传 ${linkedCounter.get()} / 拉取 ${pulledCounter.get()} / 留存 ${archivedCounter.get()}" +
                if (failCount > 0) " / 失败 $failCount（已跳过保护）" else ""
            onLog(summary)
            updateProgress(summary, pulledCounter.get() + uploadedCounter.get(), pulledCounter.get() + uploadedCounter.get(), SyncRunState.COMPLETED)
        } catch (ce: CancellationException) {
            speedTracker.resetSpeed()
            onLog("🛑 同步已手动停止（未确认项请下次同步核对）")
            updateProgress("已停止（已完成项已安全保存）", _progress.value.current, _progress.value.total, SyncRunState.CANCELLED)
        } catch (t: Throwable) {
            speedTracker.resetSpeed()
            onLog("❌ 同步出错：${t.message}")
            updateProgress("同步出错：${t.message}", _progress.value.current, _progress.value.total, SyncRunState.FAILED)
        } finally {
            controller.activeApi = null
        }
    }

    /**
     * Repairs filesystem `mtime` and MediaStore `DATE_TAKEN` for already-synced local files
     * without re-downloading any bytes, then updates coordinator `modified_at` so next sync stays fast.
     */
    suspend fun repairSyncedTimestamps(
        settings: SyncSettings,
        onLog: (String) -> Unit,
    ) = withContext(Dispatchers.IO) {
        val api = CoordinatorApi(settings.serverUrl, settings.syncToken, maxConcurrency = 8)
        if (!gallery.hasAllFilesAccess()) {
            onLog("⚠️ 尚未授予「所有文件访问权限」，Android 11+ 禁止修改文件真实修改时间（mtime），请先点击授权后再校准")
        }
        _progress.value = SyncProgress(
            runState = SyncRunState.RUNNING,
            phase = "读取云端原始拍摄时间...",
        )
        onLog("🕒 正在拉取本机已同步文件的云端原始拍摄时间...")
        val resp = api.getDeviceTimestamps(settings.deviceId)
        val total = resp.items.size
        if (total == 0) {
            onLog("ℹ️ 本机暂无已同步记录需要校准")
            _progress.value = SyncProgress(runState = SyncRunState.COMPLETED, phase = "无需校准")
            return@withContext
        }

        onLog("🕒 开始校准本机 $total 项文件的真实修改时间（mtime）与相册拍摄时间...")
        var repaired = 0
        var checked = 0
        val ackBatch = mutableListOf<AckPulledItemDto>()

        for (item in resp.items) {
            checked += 1
            val newModSec = gallery.repairLocalAssetTimestamp(
                localId = item.localId,
                canonicalTakenAtSec = item.canonicalTakenAt,
                mimeType = item.mimeType,
            )
            if (newModSec != null) {
                repaired += 1
                ackBatch.add(
                    AckPulledItemDto(
                        immichAssetId = item.immichAssetId,
                        localId = item.localId,
                        localSha1 = item.localSha1,
                        fileSize = item.fileSize,
                        modifiedAt = newModSec,
                        exifPatched = false,
                    )
                )
                if (ackBatch.size >= 200) {
                    runCatching {
                        api.ackPulled(
                            AckPulledRequest(
                                deviceId = settings.deviceId,
                                items = ackBatch.toList(),
                                cursorTakenAt = null,
                                cursorAssetId = null,
                            )
                        )
                    }
                    ackBatch.clear()
                }
            }
            if (checked % 50 == 0 || checked == total) {
                _progress.value = SyncProgress(
                    runState = SyncRunState.RUNNING,
                    phase = "校准文件时间中（已修复 $repaired / 检查 $checked）",
                    current = checked,
                    total = total,
                )
            }
        }

        if (ackBatch.isNotEmpty()) {
            runCatching {
                api.ackPulled(
                    AckPulledRequest(
                        deviceId = settings.deviceId,
                        items = ackBatch.toList(),
                        cursorTakenAt = null,
                        cursorAssetId = null,
                    )
                )
            }
        }

        val doneMsg = "✅ 时间校准完成：共检查 $total 项，修复 $repaired 项文件真实修改时间与相册日期"
        onLog(doneMsg)
        _progress.value = SyncProgress(
            runState = SyncRunState.COMPLETED,
            phase = doneMsg,
            current = total,
            total = total,
        )
    }

    /**
     * Reconciles cloud Immich album assignments onto already-synced local Android files
     * by updating MediaStore `RELATIVE_PATH` (preserving `_id` / `local_id` and capture timestamps).
     */
    suspend fun reconcileSyncedAlbums(
        settings: SyncSettings,
        onLog: (String) -> Unit,
    ) = withContext(Dispatchers.IO) {
        val api = CoordinatorApi(settings.serverUrl, settings.syncToken, maxConcurrency = 8)
        _progress.value = SyncProgress(
            runState = SyncRunState.RUNNING,
            phase = "刷新 Immich 云端相册索引...",
        )
        onLog("📁 开始同步云端相册归属（先刷新 Immich 最新相册映射）...")
        runCatching { api.bootstrapImmich() }.onFailure { err ->
            onLog("ℹ️ 刷新最新 Immich 索引失败（将使用协调服务现有索引继续）：${err.message}")
        }

        _progress.value = SyncProgress(
            runState = SyncRunState.RUNNING,
            phase = "查询已同步资产的云端相册...",
        )
        val resp = api.getDeviceTimestamps(settings.deviceId)
        val total = resp.items.size
        if (total == 0) {
            onLog("ℹ️ 本机暂无已同步资产记录，请先执行一次双向同步")
            _progress.value = SyncProgress(runState = SyncRunState.COMPLETED, phase = "无需核对相册")
            return@withContext
        }

        var checked = 0
        var moved = 0
        var unchanged = 0
        var missing = 0
        var skipped = 0
        var noAlbum = 0

        for (item in resp.items) {
            checked += 1
            val desiredAlbum = item.albumName?.trim().orEmpty()
            if (desiredAlbum.isEmpty()) {
                noAlbum += 1
            } else {
                val isVideo = item.mediaType.equals("VIDEO", ignoreCase = true) ||
                    item.mimeType.startsWith("video/", ignoreCase = true)
                when (
                    gallery.reconcileLocalAlbum(
                        localId = item.localId,
                        desiredAlbum = desiredAlbum,
                        isVideo = isVideo,
                        canonicalTakenAtSec = item.canonicalTakenAt,
                        defaultAlbumName = settings.defaultUnassignedAlbum,
                    )
                ) {
                    "moved" -> moved += 1
                    "unchanged" -> unchanged += 1
                    "missing" -> missing += 1
                    else -> skipped += 1
                }
            }
            if (checked % 50 == 0 || checked == total) {
                _progress.value = SyncProgress(
                    runState = SyncRunState.RUNNING,
                    phase = "核对云端相册归属（已归类 $moved / 检查 $checked）",
                    current = checked,
                    total = total,
                )
            }
        }

        val summary = buildString {
            append("✅ 云端相册归属核对完成：移动归册 $moved 项 / 已在目标相册 $unchanged 项")
            if (skipped > 0) append(" / 受系统分区权限跳过 $skipped 项")
            if (missing > 0) append(" / 本机未找到 $missing 项")
            if (noAlbum > 0) append(" / 云端未分册 $noAlbum 项")
        }
        onLog(summary)
        if (skipped > 0) {
            onLog("ℹ️ 提示：受 Android 分区存储限制，非本应用创建的系统相册原图无法跨目录移动（已安全跳过，不影响同步记录）。")
        }
        _progress.value = SyncProgress(
            runState = SyncRunState.COMPLETED,
            phase = summary,
            current = total,
            total = total,
        )
    }
}

fun formatBytes(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kb = bytes / 1024.0
    if (kb < 1024.0) return "%.1f KB".format(kb)
    val mb = kb / 1024.0
    if (mb < 1024.0) return "%.1f MB".format(mb)
    val gb = mb / 1024.0
    return "%.2f GB".format(gb)
}

fun formatSpeed(bytesPerSec: Double): String {
    if (bytesPerSec <= 1.0) return "0 MB/s"
    val mb = bytesPerSec / (1024.0 * 1024.0)
    return if (mb >= 1.0) "%.1f MB/s".format(mb) else "%.0f KB/s".format(bytesPerSec / 1024.0)
}
