package com.immichmeshsync.android

import android.content.Context
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.io.File

data class SyncConfig(
    val serverUrl: String,
    val token: String,
    val deviceId: String,
    val deviceName: String,
    val patchExifForNonExifJpeg: Boolean = true,
)

class SyncRunner(
    private val context: Context,
    private val gallery: GalleryRepository,
) {
    /**
     * Executes full foreground mirror sync:
     * 1. Register device & scan lightweight MediaStore manifest
     * 2. Submit Gzip manifest -> handle deletion circuit breaker via [onConfirmDeletes]
     * 3. Hash new items in batches -> deduplicate/link -> two-lane upload missing items
     * 4. Full ascending pull loop (parallel download to cache -> serial ASC write -> ack-pulled)
     */
    suspend fun runFullSync(
        cfg: SyncConfig,
        onLog: (String) -> Unit,
        onConfirmDeletes: suspend (candidates: List<DeletedCandidateDto>, reason: String?) -> Boolean,
    ) = withContext(Dispatchers.IO) {
        val api = CoordinatorApi(cfg.serverUrl, cfg.token)

        onLog("1/5 注册设备并连接协调服务...")
        val reg = api.registerDevice(
            RegisterDeviceRequest(
                deviceId = cfg.deviceId,
                platform = "android",
                deviceName = cfg.deviceName,
            )
        )

        onLog("2/5 扫描本机相册轻量清单...")
        val localItems = gallery.scanAllMedia()
        val localById = localItems.associateBy { it.localId }
        val availBytes = gallery.availableStorageBytes()
        onLog("扫描完成：共 ${localItems.size} 项，可用空间 ${availBytes / (1024 * 1024 * 1024)} GB")

        val manifestResp = api.submitManifestGzip(
            ManifestRequest(
                deviceId = cfg.deviceId,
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

        if (manifestResp.restoredFromRetentionCount > 0) {
            onLog("检测到 ${manifestResp.restoredFromRetentionCount} 张照片已在 Immich Web 恢复")
        }

        // Handle local deletions -> Immich retention archive (with circuit breaker!)
        if (manifestResp.deletedCandidates.isNotEmpty()) {
            val proceed = if (manifestResp.requiresDeleteConfirm) {
                onLog("⚠️ 触发删除熔断，等待用户确认 (${manifestResp.deletedCandidates.size} 张)")
                onConfirmDeletes(manifestResp.deletedCandidates, manifestResp.deleteConfirmReason)
            } else {
                true
            }
            if (proceed) {
                val res = api.confirmDeletes(
                    cfg.deviceId,
                    manifestResp.deletedCandidates.map { it.localId },
                )
                onLog("已将 ${res.archivedCount} 张本地删除照片移入 Immich 留存相册")
            } else {
                onLog("已跳过本次删除归档确认")
            }
        }

        if (manifestResp.pendingLocalCleanup.isNotEmpty()) {
            onLog("提示：有 ${manifestResp.pendingLocalCleanup.size} 张本机照片已在其他设备移入留存区")
        }

        // 3. Batch SHA-1 hashing + dedup link + two-lane upload
        val needHash = manifestResp.needHashLocalIds.mapNotNull { localById[it] }
        if (needHash.isNotEmpty()) {
            onLog("3/5 正在对 ${needHash.size} 个新增/变更文件计算流式 SHA-1 并查重...")
            val toUpload = mutableListOf<LocalMediaItem>()
            for (chunk in needHash.chunked(500)) {
                val hashItems = chunk.map { item ->
                    val sha1 = gallery.computeSha1Hex(item.contentUri)
                    HashCheckItemDto(
                        localId = item.localId,
                        sha1 = sha1,
                        fileSize = item.fileSize,
                        modifiedAt = item.modifiedAtSeconds,
                    )
                }
                val chk = api.checkHashes(cfg.deviceId, hashItems)
                val missingSet = chk.missingLocalIds.toHashSet()
                toUpload.addAll(chunk.filter { it.localId in missingSet })
            }

            if (toUpload.isNotEmpty()) {
                val smallFiles = toUpload.filter { it.fileSize < reg.largeFileThresholdBytes }
                val largeFiles = toUpload.filter { it.fileSize >= reg.largeFileThresholdBytes }
                onLog("开始双车道上传：小文件 ${smallFiles.size} 个（${reg.recommendedSmallConcurrency}并发），大视频 ${largeFiles.size} 个（单并发）")

                val smallSem = Semaphore(reg.recommendedSmallConcurrency.coerceAtLeast(1))
                coroutineScope {
                    smallFiles.map { item ->
                        async {
                            smallSem.withPermit {
                                api.uploadStreaming(context.contentResolver, cfg.deviceId, item)
                            }
                        }
                    }.awaitAll()
                }
                for (big in largeFiles) {
                    onLog("上传大文件：${big.displayName} (${big.fileSize / (1024 * 1024)} MB)")
                    api.uploadStreaming(context.contentResolver, cfg.deviceId, big)
                }
                onLog("上传阶段完成")
            } else {
                onLog("全部新增文件均已秒传关联到 Immich 现有资产")
            }
        } else {
            onLog("3/5 无新增文件需要上传")
        }

        // 4. Check storage before full ascending pull
        if (!manifestResp.pullSummary.storageSufficient) {
            val needGb = manifestResp.pullSummary.missingTotalBytes / (1024 * 1024 * 1024)
            onLog("❌ 本机剩余空间不足！待拉取 ${manifestResp.pullSummary.missingCount} 项（约 $needGb GB），已停止拉取")
            return@withContext
        }

        onLog("4/5 开始按拍摄时间升序全量拉取（预计 ${manifestResp.pullSummary.missingCount} 项）...")
        val dlDir = File(context.cacheDir, "pull_tmp").apply { mkdirs() }
        val dlSem = Semaphore(4)
        var totalPulled = 0

        while (true) {
            val batch = api.pullBatch(cfg.deviceId, limit = 100)
            if (batch.items.isEmpty()) break

            // Concurrent download to cache
            val downloaded = coroutineScope {
                batch.items.map { asset ->
                    async {
                        dlSem.withPermit {
                            val tmpFile = File(dlDir, "${asset.immichAssetId}.tmp")
                            val dl = api.downloadToTempFile(
                                assetId = asset.immichAssetId,
                                patchExif = cfg.patchExifForNonExifJpeg,
                                targetFile = tmpFile,
                            )
                            asset to dl
                        }
                    }
                }.awaitAll()
            }

            // Strictly serial ASC insertion into MediaStore (preserves gallery order)
            val ackItems = mutableListOf<AckPulledItemDto>()
            for ((asset, dl) in downloaded) {
                try {
                    val newLocalId = gallery.insertPulledAsset(asset, dl.file)
                    ackItems.add(
                        AckPulledItemDto(
                            immichAssetId = asset.immichAssetId,
                            localId = newLocalId,
                            localSha1 = dl.sha1Hex,
                            fileSize = dl.file.length(),
                            modifiedAt = asset.canonicalTakenAt,
                            exifPatched = dl.exifPatched,
                        )
                    )
                } finally {
                    dl.file.delete()
                }
            }

            api.ackPulled(
                AckPulledRequest(
                    deviceId = cfg.deviceId,
                    items = ackItems,
                    cursorTakenAt = batch.nextCursorTakenAt,
                    cursorAssetId = batch.nextCursorAssetId,
                )
            )
            totalPulled += ackItems.size
            onLog("已按时间顺序落盘并确认：$totalPulled 项")

            if (!batch.hasMore) break
        }

        onLog("5/5 同步全部完成！本次拉取 $totalPulled 项")
    }
}
