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
data class PullSummaryDto(
    @SerialName("missing_count") val missingCount: Long,
    @SerialName("missing_total_bytes") val missingTotalBytes: Long,
    @SerialName("storage_sufficient") val storageSufficient: Boolean,
)

@Serializable
data class ManifestResponse(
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
    val duplicate: Boolean,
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
    @SerialName("exif_status") val exifStatus: String,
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

data class DownloadedFileResult(
    val file: File,
    val sha1Hex: String,
    val exifPatched: Boolean,
)

class CoordinatorApi(
    baseUrl: String,
    private val token: String,
) {
    private val base = baseUrl.trimEnd('/')
    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
    }
    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()

    private val client = OkHttpClient.Builder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(10, TimeUnit.MINUTES)
        .writeTimeout(10, TimeUnit.MINUTES)
        .build()

    private fun authBuilder(url: String): Request.Builder =
        Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $token")

    fun healthCheck(): HealthResponse {
        val httpReq = authBuilder("$base/api/v1/health").get().build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "healthCheck failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun bootstrapImmich(): BootstrapResponse {
        val body = "{}".toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/admin/bootstrap-immich").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "bootstrapImmich failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun registerDevice(req: RegisterDeviceRequest): RegisterDeviceResponse {
        val body = json.encodeToString(req).toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/devices/register").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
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
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "manifest failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun confirmDeletes(deviceId: String, localIds: List<String>): ConfirmDeletesResponse {
        val body = json.encodeToString(ConfirmDeletesRequest(deviceId, localIds))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/confirm-deletes").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "confirmDeletes failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun checkHashes(deviceId: String, items: List<HashCheckItemDto>): CheckHashesResponse {
        val body = json.encodeToString(CheckHashesRequest(deviceId, items))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/check-hashes").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "checkHashes failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun uploadStreaming(
        resolver: ContentResolver,
        deviceId: String,
        item: LocalMediaItem,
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
                    }
                }
            }
        }

        val multipart = MultipartBody.Builder()
            .setType(MultipartBody.FORM)
            .addFormDataPart("device_id", deviceId)
            .addFormDataPart("local_id", item.localId)
            .addFormDataPart("original_filename", item.displayName)
            .addFormDataPart("media_type", item.mediaType)
            .addFormDataPart("taken_at", item.takenAtSeconds.toString())
            .addFormDataPart("modified_at", item.modifiedAtSeconds.toString())
            .addFormDataPart("file", item.displayName, streamBody)
            .build()

        val httpReq = authBuilder("$base/api/v1/sync/upload").post(multipart).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "upload failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun pullBatch(deviceId: String, limit: Int = 200): PullBatchResponse {
        val encodedId = java.net.URLEncoder.encode(deviceId, "UTF-8")
        val url = "$base/api/v1/sync/pull-batch?device_id=$encodedId&limit=$limit"
        val httpReq = authBuilder(url).get().build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "pullBatch failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun downloadToTempFile(
        assetId: String,
        patchExif: Boolean,
        targetFile: File,
    ): DownloadedFileResult {
        val url = "$base/api/v1/sync/download/$assetId?patch_exif=$patchExif"
        val httpReq = authBuilder(url).get().build()
        client.newCall(httpReq).execute().use { resp ->
            check(resp.isSuccessful) { "download $assetId failed (${resp.code})" }
            val patched = resp.header("x-exif-patched").equals("true", ignoreCase = true)
            val digest = MessageDigest.getInstance("SHA-1")
            val bodyStream = resp.body?.byteStream() ?: error("empty download body")
            bodyStream.use { input ->
                FileOutputStream(targetFile).use { out ->
                    val buf = ByteArray(256 * 1024)
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        digest.update(buf, 0, n)
                        out.write(buf, 0, n)
                    }
                }
            }
            val sha1Hex = digest.digest().joinToString("") { "%02x".format(it) }
            return DownloadedFileResult(targetFile, sha1Hex, patched)
        }
    }

    fun ackPulled(req: AckPulledRequest): AckPulledResponse {
        val body = json.encodeToString(req).toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/ack-pulled").post(body).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "ackPulled failed (${resp.code}): $text" }
            return json.decodeFromString(text)
        }
    }

    fun ackCleaned(deviceId: String, localIds: List<String>): Int {
        val payload = json.encodeToString(ConfirmDeletesRequest(deviceId, localIds))
            .toRequestBody(jsonMediaType)
        val httpReq = authBuilder("$base/api/v1/sync/ack-cleaned").post(payload).build()
        client.newCall(httpReq).execute().use { resp ->
            val text = resp.body?.string().orEmpty()
            check(resp.isSuccessful) { "ackCleaned failed (${resp.code}): $text" }
            return Regex("\"cleaned\"\\s*:\\s*(\\d+)").find(text)?.groupValues?.get(1)?.toIntOrNull() ?: 0
        }
    }
}
