package com.immichmeshsync.android

import android.content.ContentResolver
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.os.StatFs
import android.provider.MediaStore
import java.io.File
import java.io.FileInputStream
import java.security.MessageDigest

data class LocalMediaItem(
    val localId: String,
    val contentUri: Uri,
    val displayName: String,
    val mimeType: String,
    val mediaType: String, // "IMAGE" | "VIDEO"
    val fileSize: Long,
    val modifiedAtSeconds: Long,
    val takenAtSeconds: Long,
    val bucketName: String? = null,
)

class GalleryRepository(private val context: Context) {
    private val resolver: ContentResolver = context.contentResolver

    fun availableStorageBytes(): Long {
        val stat = StatFs(Environment.getExternalStorageDirectory().path)
        return stat.availableBytes
    }

    /**
     * Lightweight projection scan across Images + Video.
     * Avoids allocating bitmaps or heavy metadata objects so ~100k items stay under ~15 MB RAM.
     */
    fun scanAllMedia(): List<LocalMediaItem> {
        val results = ArrayList<LocalMediaItem>(4096)
        scanCollection(
            collection = MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
            mediaType = "IMAGE",
            idPrefix = "img:",
            out = results,
        )
        scanCollection(
            collection = MediaStore.Video.Media.EXTERNAL_CONTENT_URI,
            mediaType = "VIDEO",
            idPrefix = "vid:",
            out = results,
        )
        return results
    }

    private fun scanCollection(
        collection: Uri,
        mediaType: String,
        idPrefix: String,
        out: MutableList<LocalMediaItem>,
    ) {
        val projection = arrayOf(
            MediaStore.MediaColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.DATE_MODIFIED,
            MediaStore.MediaColumns.DATE_TAKEN,
            MediaStore.MediaColumns.BUCKET_DISPLAY_NAME,
        )
        val selection = "${MediaStore.MediaColumns.IS_PENDING} = 0"

        resolver.query(collection, projection, selection, null, null)?.use { cursor ->
            val idxId = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns._ID)
            val idxName = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns.DISPLAY_NAME)
            val idxMime = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns.MIME_TYPE)
            val idxSize = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns.SIZE)
            val idxMod = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns.DATE_MODIFIED)
            val idxTaken = cursor.getColumnIndexOrThrow(MediaStore.MediaColumns.DATE_TAKEN)
            val idxBucket = cursor.getColumnIndex(MediaStore.MediaColumns.BUCKET_DISPLAY_NAME)

            while (cursor.moveToNext()) {
                val rowId = cursor.getLong(idxId)
                val size = cursor.getLong(idxSize)
                if (size <= 0L) continue

                val modSec = cursor.getLong(idxMod)
                val takenMs = cursor.getLong(idxTaken)
                val takenSec = if (takenMs > 0L) takenMs / 1000L else modSec
                val bucket = if (idxBucket >= 0) cursor.getString(idxBucket) else null

                out.add(
                    LocalMediaItem(
                        localId = "$idPrefix$rowId",
                        contentUri = ContentUris.withAppendedId(collection, rowId),
                        displayName = cursor.getString(idxName) ?: "$rowId.bin",
                        mimeType = cursor.getString(idxMime)
                            ?: if (mediaType == "VIDEO") "video/mp4" else "image/jpeg",
                        mediaType = mediaType,
                        fileSize = size,
                        modifiedAtSeconds = modSec,
                        takenAtSeconds = takenSec,
                        bucketName = bucket,
                    )
                )
            }
        }
    }

    /** Streaming O(1)-memory SHA-1 computation with 256 KB buffer. */
    fun computeSha1Hex(uri: Uri): String {
        val digest = MessageDigest.getInstance("SHA-1")
        val input = resolver.openInputStream(uri) ?: error("Cannot open $uri for hashing")
        input.use { stream ->
            val buf = ByteArray(256 * 1024)
            while (true) {
                val n = stream.read(buf)
                if (n <= 0) break
                digest.update(buf, 0, n)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun sanitizeAlbumFolder(raw: String?): String? {
        val cleaned = raw
            ?.trim()
            ?.replace(Regex("[\\\\/:*?\"<>|]"), "_")
            ?.trim('.')
            ?.trim()
            ?.take(80)
        return cleaned?.takeIf { it.isNotEmpty() }
    }

    /**
     * Atomically writes a downloaded file into MediaStore under `DCIM/<CloudAlbumName>` with
     * explicit DATE_TAKEN and DATE_MODIFIED.
     *
     * Using `DCIM/<AlbumName>` for BOTH images and videos ensures Android Gallery groups photos
     * and videos of the same cloud album into ONE unified album (instead of splitting into
     * duplicate Pictures/<Album> + Movies/<Album> buckets).
     */
    fun insertPulledAsset(
        item: PullAssetItemDto,
        downloadedFile: File,
        defaultAlbumName: String = "Camera",
    ): String {
        val isVideo = item.mediaType.equals("VIDEO", ignoreCase = true)
        val collection = if (isVideo) {
            MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        } else {
            MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        }
        val targetAlbum = sanitizeAlbumFolder(item.albumName)
            ?: sanitizeAlbumFolder(defaultAlbumName)
            ?: "Camera"
        val relPath = "${Environment.DIRECTORY_DCIM}/$targetAlbum"

        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, item.originalFilename)
            put(MediaStore.MediaColumns.MIME_TYPE, item.mimeType)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
            put(MediaStore.MediaColumns.DATE_TAKEN, item.canonicalTakenAt * 1000L)
            put(MediaStore.MediaColumns.DATE_MODIFIED, item.canonicalTakenAt)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }

        val insertedUri = resolver.insert(collection, values)
            ?: error("MediaStore insert failed for ${item.originalFilename}")

        try {
            resolver.openOutputStream(insertedUri)?.use { out ->
                FileInputStream(downloadedFile).use { input ->
                    val buf = ByteArray(256 * 1024)
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        out.write(buf, 0, n)
                    }
                }
            } ?: error("Cannot open MediaStore output stream")

            val commitValues = ContentValues().apply {
                put(MediaStore.MediaColumns.IS_PENDING, 0)
                put(MediaStore.MediaColumns.DATE_TAKEN, item.canonicalTakenAt * 1000L)
                put(MediaStore.MediaColumns.DATE_MODIFIED, item.canonicalTakenAt)
            }
            resolver.update(insertedUri, commitValues, null, null)
        } catch (t: Throwable) {
            resolver.delete(insertedUri, null, null)
            throw t
        }

        val rowId = ContentUris.parseId(insertedUri)
        val prefix = if (isVideo) "vid:" else "img:"
        return "$prefix$rowId"
    }
}
