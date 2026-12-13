package com.immichmeshsync.android

import android.content.ContentResolver
import android.net.Uri
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okio.BufferedSink
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import java.util.zip.GZIPOutputStream

@Serializable
data class HealthResponse(
    val status: String,
    @SerialName("immich_reachable") val immichReachable: Boolean,
    @SerialName("immich_version") val immichVersion: String? = null,
    @SerialName("immich_uses_visibility_api") val immichUsesVisibilityApi: Boolean = false,
    @SerialName("retention_album_id") val retentionAlbumId: String? = null,
    @SerialName("tracked_assets") val trackedAssets: Long = 0,
)

@Serializable
data class BootstrapResponse(
    @SerialName("imported_or_updated") val importedOrUpdated: Int,
    @SerialName("active_count") val activeCount: Int,
    @SerialName("archived_count") val archivedCount: Int,
    @SerialName("pruned_count") val prunedCount: Int = 0,
)

@Serializable
data class RegisterDeviceRequest(
    @SerialName("device_id") val deviceId: String,
    val platform: String = "android",
    @SerialName("device_name") val deviceName: String,
)

@Serializable
data class RegisterDeviceResponse(
    @SerialName("device_id") val deviceId: String,
    val platform: String,
    @SerialName("last_pull_taken_at") val lastPullTakenAt: Long,
    @SerialName("last_pull_asset_id") val lastPullAssetId: String,
    @SerialName("recommended_small_concurrency") val recommendedSmallConcurrency: Int,
    @SerialName("recommended_large_concurrency") val recommendedLargeConcurrency: Int,
    @SerialName("large_file_threshold_bytes") val largeFileThresholdBytes: Long,
)

@Serializable
data class ManifestItemDto(
    @SerialName("local_id") val localId: String,
    @SerialName("file_size") val fileSize: Long,
    @SerialName("modified_at") val modifiedAt: Long,
    @SerialName("taken_at") val takenAt: Long,
)

@Serializable
data class ManifestRequest(
    @SerialName("scan_complete") val scanComplete: Boolean,
    @SerialName("device_id") val deviceId: String,
    @SerialName("available_storage_bytes") val availableStorageBytes: Long,
    val items: List<ManifestItemDto>,
)

@Serializable
data class DeletedCandidateDto(
    @SerialName("local_id") val localId: String,
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("original_filename") val originalFilename: String,
    @SerialName("canonical_taken_at") val canonicalTakenAt: Long,
)

@Serializable
data class PendingLocalCleanupDto(
    @SerialName("local_id") val localId: String,
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("original_filename") val originalFilename: String,
)

@Serializable
data class PullAlbumSummaryDto(
    @SerialName("album_name") val albumName: String? = null,
    @SerialName("missing_count") val missingCount: Long,
    @SerialName("missing_bytes") val missingBytes: Long,
    @SerialName("cover_asset_id") val coverAssetId: String? = null,
)

@Serializable
data class PullSummaryDto(
    @SerialName("missing_count") val missingCount: Long,
    @SerialName("missing_total_bytes") val missingTotalBytes: Long,
    @SerialName("storage_sufficient") val storageSufficient: Boolean,
    val albums: List<PullAlbumSummaryDto> = emptyList(),
)

@Serializable
data class ManifestResponse(
    @SerialName("manifest_id") val manifestId: String? = null,
    @SerialName("need_hash_local_ids") val needHashLocalIds: List<String>,
    @SerialName("deleted_candidates") val deletedCandidates: List<DeletedCandidateDto>,
    @SerialName("requires_delete_confirm") val requiresDeleteConfirm: Boolean,
    @SerialName("delete_confirm_reason") val deleteConfirmReason: String? = null,
    @SerialName("pending_local_cleanup") val pendingLocalCleanup: List<PendingLocalCleanupDto>,
    @SerialName("pull_summary") val pullSummary: PullSummaryDto,
    @SerialName("restored_from_retention_count") val restoredFromRetentionCount: Int,
)

@Serializable
data class ConfirmDeletesRequest(
    @SerialName("device_id") val deviceId: String,
    @SerialName("local_ids") val localIds: List<String>,
    @SerialName("manifest_id") val manifestId: String? = null,
)

@Serializable
data class ConfirmDeletesResponse(
    @SerialName("archived_count") val archivedCount: Int,
    @SerialName("retention_album_id") val retentionAlbumId: String,
)

@Serializable
data class HashCheckItemDto(
    @SerialName("local_id") val localId: String,
    val sha1: String,
    @SerialName("payload_sha1") val payloadSha1: String? = null,
    @SerialName("file_size") val fileSize: Long,
    @SerialName("modified_at") val modifiedAt: Long,
)

@Serializable
data class CheckHashesRequest(
    @SerialName("device_id") val deviceId: String,
    val items: List<HashCheckItemDto>,
)

@Serializable
data class CheckHashesResponse(
    @SerialName("missing_local_ids") val missingLocalIds: List<String>,
)

@Serializable
data class UploadResponse(
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("raw_sha1") val rawSha1: String,
    @SerialName("canonical_taken_at") val canonicalTakenAt: Long,
    @SerialName("tz_offset_seconds") val tzOffsetSeconds: Int = 0,
    @SerialName("explicit_tz_offset_seconds") val explicitTzOffsetSeconds: Int? = null,
    val duplicate: Boolean,
    @SerialName("live_photo_video_id") val livePhotoVideoId: String? = null,
)

@Serializable
data class PullAssetItemDto(
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("raw_sha1") val rawSha1: String,
    @SerialName("media_type") val mediaType: String,
    @SerialName("mime_type") val mimeType: String,
    @SerialName("original_filename") val originalFilename: String,
    @SerialName("file_size") val fileSize: Long,
    @SerialName("canonical_taken_at") val canonicalTakenAt: Long,
    @SerialName("tz_offset_seconds") val tzOffsetSeconds: Int,
    @SerialName("explicit_tz_offset_seconds") val explicitTzOffsetSeconds: Int? = null,
    @SerialName("exif_status") val exifStatus: String,
    @SerialName("album_name") val albumName: String? = null,
    @SerialName("live_photo_video_id") val livePhotoVideoId: String? = null,
)

@Serializable
data class PullBatchResponse(
    val items: List<PullAssetItemDto>,
    @SerialName("next_cursor_taken_at") val nextCursorTakenAt: Long,
    @SerialName("next_cursor_asset_id") val nextCursorAssetId: String,
    @SerialName("has_more") val hasMore: Boolean,
)

@Serializable
data class AckPulledItemDto(
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("local_id") val localId: String,
    @SerialName("local_sha1") val localSha1: String,
    @SerialName("file_size") val fileSize: Long,
    @SerialName("modified_at") val modifiedAt: Long,
    @SerialName("exif_patched") val exifPatched: Boolean,
)

@Serializable
data class AckPulledRequest(
    @SerialName("device_id") val deviceId: String,
    val items: List<AckPulledItemDto>,
    @SerialName("cursor_taken_at") val cursorTakenAt: Long?,
    @SerialName("cursor_asset_id") val cursorAssetId: String?,
)

@Serializable
data class AckPulledResponse(
    val acknowledged: Int,
    @SerialName("last_pull_taken_at") val lastPullTakenAt: Long,
    @SerialName("last_pull_asset_id") val lastPullAssetId: String,
)

@Serializable
data class DeviceTimestampItemDto(
    @SerialName("local_id") val localId: String,
    @SerialName("immich_asset_id") val immichAssetId: String,
    @SerialName("local_sha1") val localSha1: String,
    @SerialName("file_size") val fileSize: Long,
    @SerialName("canonical_taken_at") val canonicalTakenAt: Long,
    @SerialName("media_type") val mediaType: String,
    @SerialName("mime_type") val mimeType: String,
    @SerialName("original_filename") val originalFilename: String,
    @SerialName("album_name") val albumName: String? = null,
)

@Serializable
data class DeviceTimestampsResponse(
    val items: List<DeviceTimestampItemDto> = emptyList(),
)

data class DownloadedFileResult(
    val file: File,
    val sha1Hex: String,
    val exifPatched: Boolean,
)

class CoordinatorApi(
    baseUrl: String,
    private val token: String,
    maxConcurrency: Int = 16,
) {
    private val base = baseUrl.trimEnd('/')
    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
    }
    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()

    private val client: OkHttpClient = run {
        val perHost = maxOf(16, maxConcurrency * 2)
        val dispatcher = okhttp3.Dispatcher().apply {
            maxRequests = maxOf(64, perHost * 2)
            maxRequestsPerHost = perHost
        }
        OkHttpClient.Builder()
            .dispatcher(dispatcher)
            .connectionPool(okhttp3.ConnectionPool(perHost, 5, TimeUnit.MINUTES))
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(10, TimeUnit.MINUTES)
            .writeTimeout(10, TimeUnit.MINUTES)
            .build()
    }

    fun cancelTransfers() = client.dispatcher.cancelAll()

    private fun authBuilder(url: String): Request.Builder =
        Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $token")

    fun healthCheck(): HealthResponse {
        val httpReq = authBuilder("$base/api/v1/health").get().build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "healthCheck failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun bootstrapImmich(): BootstrapResponse {
        val body = "{}".toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/admin/bootstrap-immich").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "bootstrapImmich failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun registerDevice(req: RegisterDeviceRequest): RegisterDeviceResponse {
        val body = json.encodeToString(req).toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/devices/register").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "registerDevice failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun submitManifestGzip(req: ManifestRequest): ManifestResponse {
        val raw = json.encodeToString(req).toByteArray(Charsets.UTF_8)
        val baos = ByteArrayOutputStream()
        GZIPOutputStream(baos).use { it.write(raw) }
        val gzBody = baos.toByteArray().toRequestBody(jsonMediaType)

        val httpReq = authBuilder("$base/api/v1/sync/manifest")
            .header("Content-Encoding", "gzip")
            .post(gzBody)
            .build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "manifest failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun confirmDeletes(deviceId: String, localIds: List<String>, manifestId: String): ConfirmDeletesResponse {
        val body = json.encodeToString(ConfirmDeletesRequest(deviceId, localIds, manifestId))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/confirm-deletes").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "confirmDeletes failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun checkHashes(deviceId: String, items: List<HashCheckItemDto>): CheckHashesResponse {
        val body = json.encodeToString(CheckHashesRequest(deviceId, items))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/check-hashes").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "checkHashes failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun uploadStreaming(
        resolver: ContentResolver,
        deviceId: String,
        item: LocalMediaItem,
        syncAlbumName: Boolean = true,
        onBytesTransferred: ((Long) -> Unit)? = null,
    ): UploadResponse {
        val streamBody = object : RequestBody() {
            override fun contentType() = item.mimeType.toMediaType()
            override fun contentLength() = -1L
            override fun writeTo(sink: BufferedSink) {
                val input = resolver.openInputStream(item.contentUri)
                    ?: error("Cannot open contentUri ${item.contentUri}")
                input.use { stream ->
                    val buf = ByteArray(256 * 1024)
                    while (true) {
                        val read = stream.read(buf)
                        if (read <= 0) break
                        sink.write(buf, 0, read)
                        onBytesTransferred?.invoke(read.toLong())
                    }
                }
            }
        }

        val multipartBuilder = MultipartBody.Builder()
            .setType(MultipartBody.FORM)
            .addFormDataPart("device_id", deviceId)
            .addFormDataPart("local_id", item.localId)
            .addFormDataPart("original_filename", item.displayName)
            .addFormDataPart("media_type", item.mediaType)
            .addFormDataPart("taken_at", item.takenAtSeconds.toString())
            .addFormDataPart("modified_at", item.modifiedAtSeconds.toString())
        val bucket = item.bucketName?.trim()
        if (syncAlbumName && !bucket.isNullOrEmpty()) {
            multipartBuilder.addFormDataPart("album_name", bucket)
        }
        val multipart = multipartBuilder
            .addFormDataPart("file", item.displayName, streamBody)
            .build()

        val httpReq = authBuilder("$base/api/v1/sync/upload").post(multipart).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "upload failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun pullBatch(
        deviceId: String,
        limit: Int = 200,
        cursorTakenAt: Long? = null,
        cursorAssetId: String? = null,
        selectedAlbums: List<String?>? = null,
        order: String? = null,
    ): PullBatchResponse {
        val encodedId = java.net.URLEncoder.encode(deviceId, "UTF-8")
        val sb = StringBuilder("$base/api/v1/sync/pull-batch?device_id=$encodedId&limit=$limit")
        if (cursorTakenAt != null) {
            sb.append("&cursor_taken_at=$cursorTakenAt")
        }
        if (!cursorAssetId.isNullOrEmpty()) {
            val encodedAid = java.net.URLEncoder.encode(cursorAssetId, "UTF-8")
            sb.append("&cursor_asset_id=$encodedAid")
        }
        if (selectedAlbums != null) {
            val arrJson = json.encodeToString(selectedAlbums)
            val encodedAlbums = java.net.URLEncoder.encode(arrJson, "UTF-8")
            sb.append("&albums_json=$encodedAlbums")
        }
        if (!order.isNullOrBlank()) {
            val encodedOrder = java.net.URLEncoder.encode(order, "UTF-8")
            sb.append("&order=$encodedOrder")
        }
        val httpReq = authBuilder(sb.toString()).get().build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "pullBatch failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun fetchThumbnailBytes(assetId: String, size: String = "thumbnail"): ByteArray? {
        val encodedAid = java.net.URLEncoder.encode(assetId, "UTF-8")
        val cleanSize = if (size == "preview") "preview" else "thumbnail"
        val url = "$base/api/v1/sync/thumbnail/$encodedAid?size=$cleanSize"
        val httpReq = authBuilder(url).get().build()
        client.newCall(httpReq).execute().use { resp ->
            if (!resp.isSuccessful) return null
            return resp.body.bytes()
        }
    }

    /**
     * Streams download to [targetFile] and performs strict integrity verification before returning:
     * 1. Verifies byte count matches HTTP Content-Length when provided.
     * 2. Verifies SHA-1 equals [expectedRawSha1] when server did not EXIF-patch the bytes.
     * 3. Verifies JPEG SOI (FF D8) + EOI (FF D9) markers when server EXIF-patched a JPEG.
     */
    fun downloadToTempFile(
        assetId: String,
        patchExif: Boolean,
        targetFile: File,
        expectedRawSha1: String? = null,
        onBytesTransferred: ((Long) -> Unit)? = null,
    ): DownloadedFileResult {
        val url = "$base/api/v1/sync/download/$assetId?patch_exif=$patchExif"
        val httpReq = authBuilder(url).get().build()
        try {
            client.newCall(httpReq).execute().use { resp ->
                check(resp.isSuccessful) { "download $assetId failed (${resp.code})" }
                val patched = resp.header("x-exif-patched").equals("true", ignoreCase = true)
                val body = resp.body
                val expectedLen = body.contentLength()
                val digest = MessageDigest.getInstance("SHA-1")
                var bytesWritten = 0L
                var first0 = -1
                var first1 = -1
                var prevByte = -1
                var lastByte = -1

                body.byteStream().use { input ->
                    FileOutputStream(targetFile).use { out ->
                        val buf = ByteArray(256 * 1024)
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            if (bytesWritten == 0L && n >= 1) first0 = buf[0].toInt() and 0xFF
                            if (bytesWritten == 0L && n >= 2) first1 = buf[1].toInt() and 0xFF
                            if (bytesWritten == 1L && first1 == -1) first1 = buf[0].toInt() and 0xFF
                            if (n >= 2) {
                                prevByte = buf[n - 2].toInt() and 0xFF
                                lastByte = buf[n - 1].toInt() and 0xFF
                            } else {
                                prevByte = lastByte
                                lastByte = buf[0].toInt() and 0xFF
                            }
                            digest.update(buf, 0, n)
                            out.write(buf, 0, n)
                            bytesWritten += n
                            onBytesTransferred?.invoke(n.toLong())
                        }
                        out.fd.sync()
                    }
                }

                if (bytesWritten <= 0L) {
                    throw java.io.IOException("Downloaded 0 bytes for $assetId")
                }
                if (expectedLen > 0L && bytesWritten != expectedLen) {
                    throw java.io.IOException(
                        "Truncated download for $assetId: expected $expectedLen bytes, got $bytesWritten"
                    )
                }

                val sha1Hex = digest.digest().joinToString("") { "%02x".format(it) }
                if (!patched && !expectedRawSha1.isNullOrBlank() && !sha1Hex.equals(expectedRawSha1, ignoreCase = true)) {
                    throw java.io.IOException(
                        "SHA-1 mismatch for $assetId: expected $expectedRawSha1, got $sha1Hex"
                    )
                }
                if (patched) {
                    val isValidJpeg = first0 == 0xFF && first1 == 0xD8 && prevByte == 0xFF && lastByte == 0xD9
                    val isValidPng = first0 == 0x89 && first1 == 0x50
                    if (!isValidJpeg && !isValidPng) {
                        throw java.io.IOException("Corrupted EXIF-patched image framing for $assetId")
                    }
                }

                return DownloadedFileResult(targetFile, sha1Hex, patched)
            }
        } catch (t: Throwable) {
            targetFile.delete()
            throw t
        }
    }

    /**
     * Opt-in full-resolution server HEIC -> Q95 JPG transcode for undecodable Apple HEICs.
     * Returns null when the coordinator does not support transcoding (501) or fails.
     */
    fun downloadHeicCompatJpgBytes(assetId: String, patchExif: Boolean = true): ByteArray? {
        val url = "$base/api/v1/sync/download/$assetId?heic_compat=jpg&patch_exif=$patchExif"
        val httpReq = authBuilder(url).get().build()
        return runCatching {
            client.newCall(httpReq).execute().use { resp ->
                if (!resp.isSuccessful) return@use null
                val bytes = resp.body.bytes()
                if (bytes.size >= 4 && (bytes[0].toInt() and 0xFF) == 0xFF && (bytes[1].toInt() and 0xFF) == 0xD8) {
                    bytes
                } else {
                    null
                }
            }
        }.getOrNull()
    }

    /**
     * Downloads a coordinator-remuxed faststart ISO MP4 companion video for a Live/Motion Photo.
     * Returns true if a valid non-empty video file was written to [targetFile].
     */
    fun downloadLiveVideoToFile(
        videoAssetId: String,
        targetFile: File,
        onBytesTransferred: ((Long) -> Unit)? = null,
    ): Boolean {
        val url = "$base/api/v1/sync/live-video/$videoAssetId"
        val httpReq = authBuilder(url).get().build()
        return try {
            client.newCall(httpReq).execute().use { resp ->
                if (!resp.isSuccessful) return false
                val body = resp.body
                var written = 0L
                body.byteStream().use { input ->
                    FileOutputStream(targetFile).use { out ->
                        val buf = ByteArray(128 * 1024)
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            out.write(buf, 0, n)
                            written += n
                            onBytesTransferred?.invoke(n.toLong())
                        }
                        out.fd.sync()
                    }
                }
                if (written <= 16L) {
                    targetFile.delete()
                    false
                } else {
                    true
                }
            }
        } catch (_: Throwable) {
            targetFile.delete()
            false
        }
    }

    fun ackPulled(req: AckPulledRequest): AckPulledResponse {
        val body = json.encodeToString(req).toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/ack-pulled").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "ackPulled failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun ackCleaned(deviceId: String, localIds: List<String>): Int {
        val payload = json.encodeToString(ConfirmDeletesRequest(deviceId, localIds))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/ack-cleaned").post(payload).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "ackCleaned failed (${resp.code}): $text" }
            return Regex("\"cleaned\"\\s*:\\s*(\\d+)").find(text)?.groupValues?.get(1)?.toIntOrNull() ?: 0
        }
    }

    fun getDeviceTimestamps(deviceId: String): DeviceTimestampsResponse {
        val encodedId = java.net.URLEncoder.encode(deviceId, "UTF-8")
        val httpReq = authBuilder("$base/api/v1/sync/device-timestamps?device_id=$encodedId").get().build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body.string()
            check(resp.isSuccessful) { "getDeviceTimestamps failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }
}
