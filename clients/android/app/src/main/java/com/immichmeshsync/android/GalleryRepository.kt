package com.immichmeshsync.android

import android.content.ContentResolver
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.provider.MediaStore
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.abs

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

data class InsertedAssetResult(
    val localId: String,
    val actualModifiedAtSeconds: Long,
    val exactMtimePreserved: Boolean,
)

class GalleryRepository(private val context: Context) {
    private val resolver: ContentResolver = context.contentResolver

    fun hasAllFilesAccess(): Boolean {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && Environment.isExternalStorageManager()
    }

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

    private fun sanitizeFilename(raw: String): String {
        val cleaned = raw
            .trim()
            .replace(Regex("[\\\\/:*?\"<>|]"), "_")
            .trimStart('.')
            .trim()
        return cleaned.ifEmpty { "asset_${System.currentTimeMillis()}.bin" }
    }

    private fun chooseUniqueDestFile(dir: File, filename: String): File {
        val clean = sanitizeFilename(filename)
        val direct = File(dir, clean)
        if (!direct.exists()) return direct

        val dot = clean.lastIndexOf('.')
        val stem = if (dot > 0) clean.substring(0, dot) else clean
        val ext = if (dot > 0) clean.substring(dot) else ""
        for (idx in 1..999) {
            val candidate = File(dir, "$stem ($idx)$ext")
            if (!candidate.exists()) return candidate
        }
        return File(dir, "${stem}_${System.currentTimeMillis()}$ext")
    }

    private fun scanFileBlocking(file: File, mimeType: String?): Uri? {
        val latch = CountDownLatch(1)
        var scannedUri: Uri? = null
        MediaScannerConnection.scanFile(
            context,
            arrayOf(file.absolutePath),
            mimeType?.let { arrayOf(it) },
        ) { _, uri ->
            scannedUri = uri
            latch.countDown()
        }
        latch.await(5, TimeUnit.SECONDS)
        return scannedUri
    }

    /**
     * Atomically writes a downloaded file into `Pictures/<CloudAlbumName>` (or `DCIM/<Album>` for
     * Camera albums) while preserving original capture timestamp (`canonicalTakenAt`):
     *
     * - Non-camera albums (`微信`, `QQ`, `截屏`, `抖音`, etc.) MUST go under `Pictures/<Album>`
     *   because Google Photos merges every subfolder under `DCIM/` into its single "Camera" folder.
     * - When `MANAGE_EXTERNAL_STORAGE` is granted: performs an atomic direct POSIX write into
     *   `/storage/emulated/0/<DCIM|Pictures>/<AlbumName>`, allowing BOTH images and videos in one
     *   single folder, calls `File.setLastModified(takenMs)` BEFORE `MediaScannerConnection.scanFile`,
     *   and updates MediaStore `DATE_TAKEN`.
     */
    fun insertPulledAsset(
        item: PullAssetItemDto,
        downloadedFile: File,
        defaultAlbumName: String = "Camera",
    ): InsertedAssetResult {
        val isVideo = item.mediaType.equals("VIDEO", ignoreCase = true)
        val collection = if (isVideo) {
            MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        } else {
            MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        }
        val prefix = if (isVideo) "vid:" else "img:"
        val (rootDir, targetAlbum) = resolveTargetAlbumDir(item.albumName, defaultAlbumName)
        val takenSec = item.canonicalTakenAt.takeIf { it > 0L } ?: (System.currentTimeMillis() / 1000L)
        val takenMs = takenSec * 1000L

        // Path A: Direct POSIX write with exact kernel mtime when All Files Access is granted
        if (hasAllFilesAccess()) {
            val publicRoot = Environment.getExternalStoragePublicDirectory(rootDir)
            val albumDir = File(publicRoot, targetAlbum)
            if (albumDir.exists() || albumDir.mkdirs()) {
                val destFile = chooseUniqueDestFile(albumDir, item.originalFilename)
                val tmpFile = File(albumDir, ".sync_tmp_${System.nanoTime()}_${destFile.name}")
                try {
                    FileInputStream(downloadedFile).use { input ->
                        FileOutputStream(tmpFile).use { out ->
                            val buf = ByteArray(256 * 1024)
                            while (true) {
                                val n = input.read(buf)
                                if (n <= 0) break
                                out.write(buf, 0, n)
                            }
                            out.fd.sync()
                        }
                    }
                    tmpFile.setLastModified(takenMs)
                    if (!tmpFile.renameTo(destFile)) {
                        error("atomic rename failed for ${destFile.absolutePath}")
                    }
                    val mtimeOk = destFile.setLastModified(takenMs)

                    val scannedUri = scanFileBlocking(destFile, item.mimeType)
                    val rowId = scannedUri?.let { runCatching { ContentUris.parseId(it) }.getOrNull() }
                        ?: queryRowIdByPath(collection, destFile.absolutePath)

                    if (rowId != null && rowId > 0L) {
                        val typedUri = ContentUris.withAppendedId(collection, rowId)
                        runCatching {
                            val cv = ContentValues().apply {
                                put(MediaStore.MediaColumns.DATE_TAKEN, takenMs)
                            }
                            resolver.update(typedUri, cv, null, null)
                        }
                        // Re-assert mtime in case MediaProvider touched anything
                        val finalMtimeOk = destFile.setLastModified(takenMs) || mtimeOk
                        val actualModSec = (destFile.lastModified() / 1000L).takeIf { it > 0L } ?: takenSec
                        return InsertedAssetResult(
                            localId = "$prefix$rowId",
                            actualModifiedAtSeconds = actualModSec,
                            exactMtimePreserved = finalMtimeOk && abs(actualModSec - takenSec) <= 2L,
                        )
                    } else {
                        // Scan failed to register — clean up and fall back to MediaStore insert
                        destFile.delete()
                    }
                } catch (_: Throwable) {
                    tmpFile.delete()
                    // Fall through to Scoped Storage MediaStore fallback below
                }
            }
        }

        // Path B: Scoped Storage MediaStore fallback
        // Note: Scoped Storage MediaStore.Video only allows Movies/ or DCIM/ (not Pictures/)
        val scopedRoot = if (isVideo && rootDir == Environment.DIRECTORY_PICTURES) {
            Environment.DIRECTORY_MOVIES
        } else {
            rootDir
        }
        val relPath = "$scopedRoot/$targetAlbum"
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, item.originalFilename)
            put(MediaStore.MediaColumns.MIME_TYPE, item.mimeType)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
            put(MediaStore.MediaColumns.DATE_TAKEN, takenMs)
            put(MediaStore.MediaColumns.DATE_MODIFIED, takenSec)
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

            // Step 1: Commit IS_PENDING = 0 (triggers ModernMediaScanner)
            val commitValues = ContentValues().apply {
                put(MediaStore.MediaColumns.IS_PENDING, 0)
            }
            resolver.update(insertedUri, commitValues, null, null)

            // Step 2: AFTER ModernMediaScanner completes, re-apply DATE_TAKEN so PNG/WebP/Video keep it
            runCatching {
                val postValues = ContentValues().apply {
                    put(MediaStore.MediaColumns.DATE_TAKEN, takenMs)
                }
                resolver.update(insertedUri, postValues, null, null)
            }

            // Step 3: Best-effort setLastModified on backing file path
            var mtimePreserved = false
            var actualModSec = System.currentTimeMillis() / 1000L
            queryPathAndModSec(insertedUri)?.let { (path, modSec) ->
                actualModSec = modSec
                val f = File(path)
                if (f.exists() && f.setLastModified(takenMs)) {
                    val after = f.lastModified() / 1000L
                    actualModSec = after
                    mtimePreserved = abs(after - takenSec) <= 2L
                }
            }

            val rowId = ContentUris.parseId(insertedUri)
            return InsertedAssetResult(
                localId = "$prefix$rowId",
                actualModifiedAtSeconds = actualModSec,
                exactMtimePreserved = mtimePreserved,
            )
        } catch (t: Throwable) {
            resolver.delete(insertedUri, null, null)
            throw t
        }
    }

    /**
     * Repairs filesystem `mtime` and MediaStore `DATE_TAKEN` for an already-synced local file
     * without re-downloading any bytes. Returns the new `modifiedAtSeconds` if updated, or null
     * if already accurate / missing / failed.
     */
    fun repairLocalAssetTimestamp(
        localId: String,
        canonicalTakenAtSec: Long,
        mimeType: String,
    ): Long? {
        if (canonicalTakenAtSec <= 0L) return null
        val (collection, rowId) = parseLocalId(localId) ?: return null
        val uri = ContentUris.withAppendedId(collection, rowId)
        val info = queryPathModAndTaken(uri) ?: return null
        val (path, currentModSec, currentTakenMs) = info
        val targetMs = canonicalTakenAtSec * 1000L

        val file = File(path)
        if (!file.exists()) return null

        val diskModSec = file.lastModified() / 1000L
        val modAlreadyOk = abs(diskModSec - canonicalTakenAtSec) <= 2L &&
            abs(currentModSec - canonicalTakenAtSec) <= 2L
        val takenAlreadyOk = abs((currentTakenMs / 1000L) - canonicalTakenAtSec) <= 2L
        if (modAlreadyOk && takenAlreadyOk) return null

        val mtimeSet = file.setLastModified(targetMs)
        if (!mtimeSet && !hasAllFilesAccess()) {
            // Still try updating DATE_TAKEN in MediaStore even without all-files access
            runCatching {
                val cv = ContentValues().apply { put(MediaStore.MediaColumns.DATE_TAKEN, targetMs) }
                resolver.update(uri, cv, null, null)
            }
            return null
        }

        // Re-scan file so MediaProvider picks up the updated filesystem mtime
        scanFileBlocking(file, mimeType)

        // Explicitly re-apply DATE_TAKEN and re-assert mtime
        runCatching {
            val cv = ContentValues().apply { put(MediaStore.MediaColumns.DATE_TAKEN, targetMs) }
            resolver.update(uri, cv, null, null)
        }
        file.setLastModified(targetMs)

        val finalModSec = (file.lastModified() / 1000L).takeIf { it > 0L } ?: canonicalTakenAtSec
        return finalModSec
    }

    private fun parseLocalId(localId: String): Pair<Uri, Long>? {
        return when {
            localId.startsWith("img:") -> {
                val id = localId.removePrefix("img:").toLongOrNull() ?: return null
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI to id
            }
            localId.startsWith("vid:") -> {
                val id = localId.removePrefix("vid:").toLongOrNull() ?: return null
                MediaStore.Video.Media.EXTERNAL_CONTENT_URI to id
            }
            else -> null
        }
    }

    @Suppress("DEPRECATION")
    private fun queryRowIdByPath(collection: Uri, absolutePath: String): Long? {
        val proj = arrayOf(MediaStore.MediaColumns._ID)
        resolver.query(
            collection,
            proj,
            "${MediaStore.MediaColumns.DATA} = ?",
            arrayOf(absolutePath),
            null,
        )?.use { c ->
            if (c.moveToFirst()) return c.getLong(0)
        }
        return null
    }

    @Suppress("DEPRECATION")
    private fun queryPathAndModSec(uri: Uri): Pair<String, Long>? {
        val proj = arrayOf(MediaStore.MediaColumns.DATA, MediaStore.MediaColumns.DATE_MODIFIED)
        resolver.query(uri, proj, null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val path = c.getString(0) ?: return null
                val mod = c.getLong(1)
                return path to mod
            }
        }
        return null
    }

    @Suppress("DEPRECATION")
    private fun queryPathModAndTaken(uri: Uri): Triple<String, Long, Long>? {
        val proj = arrayOf(
            MediaStore.MediaColumns.DATA,
            MediaStore.MediaColumns.DATE_MODIFIED,
            MediaStore.MediaColumns.DATE_TAKEN,
        )
        resolver.query(uri, proj, null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val path = c.getString(0) ?: return null
                val mod = c.getLong(1)
                val taken = c.getLong(2)
                return Triple(path, mod, taken)
            }
        }
        return null
    }
}

private fun sanitizeAlbumFolderTopLevel(raw: String?): String? {
    val cleaned = raw
        ?.trim()
        ?.replace(Regex("[\\\\/:*?\"<>|]"), "_")
        ?.trim('.')
        ?.trim()
        ?.take(80)
    return cleaned?.takeIf { it.isNotEmpty() }
}

/**
 * Resolves `(rootPublicDir, folderName)` for a cloud album:
 * - Camera-class albums (`Camera`, `相机`, `由我拍摄`, `DCIM`) -> `DCIM/<folderName>`
 * - All other albums (`微信`, `QQ`, `截屏`, `抖音`, `小红书`, etc.) -> `Pictures/<folderName>`
 *   so Google Photos and OEM galleries keep each album independent instead of merging into Camera.
 */
fun resolveTargetAlbumDir(
    albumName: String?,
    defaultAlbumName: String = "Camera",
): Pair<String, String> {
    val cleanAlbum = sanitizeAlbumFolderTopLevel(albumName)
        ?: sanitizeAlbumFolderTopLevel(defaultAlbumName)
        ?: "Camera"
    val lower = cleanAlbum.lowercase()
    val isCamera = lower in setOf("camera", "相机", "由我拍摄", "dcim")
    val root = if (isCamera) Environment.DIRECTORY_DCIM else Environment.DIRECTORY_PICTURES
    return root to cleanAlbum
}

fun formatTargetAlbumDir(albumName: String?, defaultAlbumName: String = "Camera"): String {
    val (root, folder) = resolveTargetAlbumDir(albumName, defaultAlbumName)
    return "$root/$folder"
}
