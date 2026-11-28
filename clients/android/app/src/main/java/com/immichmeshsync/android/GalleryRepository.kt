package com.immichmeshsync.android

import android.content.ContentResolver
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.provider.MediaStore
import androidx.exifinterface.media.ExifInterface
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.Calendar
import java.util.Locale
import java.util.TimeZone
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

data class PreparedPullFile(
    val file: File,
    val filename: String,
    val mimeType: String,
    val sha1Hex: String,
    val exifPatched: Boolean,
    val heicRescued: Boolean = false,
    val heicRescueSource: String? = null, // "local" | "server"
    val extOrExifRepaired: Boolean = false,
    val motionPhotoAssembled: Boolean = false,
    val extraTempFileToDelete: File? = null,
    val extraTempFilesToDelete: List<File> = emptyList(),
)

private enum class SniffedImageFormat(
    val preferredExt: String,
    val validExts: Set<String>,
    val mimeType: String,
) {
    JPEG(".jpg", setOf(".jpg", ".jpeg", ".jpe"), "image/jpeg"),
    PNG(".png", setOf(".png"), "image/png"),
    WEBP(".webp", setOf(".webp"), "image/webp"),
    HEIC(".heic", setOf(".heic", ".heif"), "image/heic"),
}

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

    /**
     * Computes `(rawSha1, payloadSha1)` for dedup checking.
     * For JPEG/PNG images (<= 60 MB), also computes the metadata-stripped image payload SHA-1
     * (byte-identical to server `compute_image_payload_sha1`) so EXIF-stripped old copies link
     * directly to EXIF-repaired cloud originals without duplicate uploads.
     */
    fun computeRawAndPayloadSha1(item: LocalMediaItem): Pair<String, String?> {
        val lowerMime = item.mimeType.lowercase()
        val lowerName = item.displayName.lowercase()
        val isJpegOrPng = lowerMime == "image/jpeg" ||
            lowerMime == "image/jpg" ||
            lowerMime == "image/png" ||
            lowerName.endsWith(".jpg") ||
            lowerName.endsWith(".jpeg") ||
            lowerName.endsWith(".png")
        val isCandidateImage = item.mediaType.equals("IMAGE", ignoreCase = true) &&
            isJpegOrPng &&
            item.fileSize in 4L..(40L * 1024L * 1024L)
        if (!isCandidateImage) {
            return computeSha1Hex(item.contentUri) to null
        }

        val input = resolver.openInputStream(item.contentUri)
            ?: error("Cannot open ${item.contentUri} for hashing")
        val bytes = input.use { it.readBytes() }
        val rawSha1 = MessageDigest.getInstance("SHA-1")
            .digest(bytes)
            .joinToString("") { "%02x".format(it) }
        val payloadSha1 = computeImagePayloadSha1(bytes)
        return rawSha1 to payloadSha1
    }

    private fun computeImagePayloadSha1(bytes: ByteArray): String? {
        if (bytes.size >= 4 && (bytes[0].toInt() and 0xFF) == 0xFF && (bytes[1].toInt() and 0xFF) == 0xD8) {
            return computeJpegPayloadSha1(bytes)
        }
        if (bytes.size >= 24 &&
            (bytes[0].toInt() and 0xFF) == 0x89 &&
            bytes[1].toInt() == 0x50 && bytes[2].toInt() == 0x4E && bytes[3].toInt() == 0x47 &&
            bytes[4].toInt() == 0x0D && bytes[5].toInt() == 0x0A &&
            bytes[6].toInt() == 0x1A && bytes[7].toInt() == 0x0A
        ) {
            return computePngPayloadSha1(bytes)
        }
        return null
    }

    private fun computeJpegPayloadSha1(bytes: ByteArray): String? {
        val digest = MessageDigest.getInstance("SHA-1")
        digest.update("JPEG:".toByteArray(Charsets.US_ASCII))
        var pos = 2
        var hashedAny = false
        val markerBuf = ByteArray(2)
        markerBuf[0] = 0xFF.toByte()

        while (pos < bytes.size) {
            if ((bytes[pos].toInt() and 0xFF) != 0xFF) return null
            while (pos < bytes.size && (bytes[pos].toInt() and 0xFF) == 0xFF) pos++
            if (pos >= bytes.size) break
            val marker = bytes[pos].toInt() and 0xFF
            pos++

            if (marker == 0xD9) {
                markerBuf[1] = 0xD9.toByte()
                digest.update(markerBuf)
                hashedAny = true
                break
            }
            if (marker in 0xD0..0xD7 || marker == 0x01 || marker == 0x00) continue
            if (marker == 0xDA) {
                var end = bytes.size
                while (end >= pos + 2 && !((bytes[end - 2].toInt() and 0xFF) == 0xFF && (bytes[end - 1].toInt() and 0xFF) == 0xD9)) {
                    end--
                }
                if (end < pos + 2) end = bytes.size
                markerBuf[1] = 0xDA.toByte()
                digest.update(markerBuf)
                digest.update(bytes, pos, end - pos)
                hashedAny = true
                break
            }
            if (pos + 2 > bytes.size) return null
            val segLen = ((bytes[pos].toInt() and 0xFF) shl 8) or (bytes[pos + 1].toInt() and 0xFF)
            if (segLen < 2 || pos + segLen > bytes.size) return null

            val isMetadata = (marker in 0xE0..0xEF) || marker == 0xFE
            if (!isMetadata) {
                markerBuf[1] = marker.toByte()
                digest.update(markerBuf)
                digest.update(bytes, pos, segLen)
                hashedAny = true
            }
            pos += segLen
        }
        if (!hashedAny) return null
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun computePngPayloadSha1(bytes: ByteArray): String? {
        val digest = MessageDigest.getInstance("SHA-1")
        digest.update("PNG:".toByteArray(Charsets.US_ASCII))
        var pos = 8
        var hashedIhdr = false
        val skipTypes = setOf("eXIf", "tEXt", "iTXt", "zTXt", "tIME", "pHYs")

        while (pos + 12 <= bytes.size) {
            val len = ((bytes[pos].toInt() and 0xFF) shl 24) or
                ((bytes[pos + 1].toInt() and 0xFF) shl 16) or
                ((bytes[pos + 2].toInt() and 0xFF) shl 8) or
                (bytes[pos + 3].toInt() and 0xFF)
            if (len < 0) return null
            val typeStr = String(bytes, pos + 4, 4, Charsets.US_ASCII)
            val dataStart = pos + 8
            val nextPos = dataStart.toLong() + len.toLong() + 4L
            if (nextPos > bytes.size.toLong()) return null

            if (typeStr !in skipTypes) {
                if (typeStr == "IHDR") hashedIhdr = true
                digest.update(bytes, pos + 4, 4)
                digest.update(bytes, dataStart, len)
            }
            pos = nextPos.toInt()
            if (typeStr == "IEND") break
        }
        if (!hashedIhdr) return null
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

    private fun computeFileSha1Hex(file: File): String {
        val digest = MessageDigest.getInstance("SHA-1")
        FileInputStream(file).use { stream ->
            val buf = ByteArray(256 * 1024)
            while (true) {
                val n = stream.read(buf)
                if (n <= 0) break
                digest.update(buf, 0, n)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun sniffImageFormat(file: File): SniffedImageFormat? {
        val header = ByteArray(16)
        val n = runCatching {
            FileInputStream(file).use { it.read(header) }
        }.getOrDefault(0)
        if (n < 2) return null
        val b0 = header[0].toInt() and 0xFF
        val b1 = header[1].toInt() and 0xFF
        if (b0 == 0xFF && b1 == 0xD8) {
            return SniffedImageFormat.JPEG
        }
        if (n >= 8 &&
            b0 == 0x89 && b1 == 0x50 &&
            (header[2].toInt() and 0xFF) == 0x4E &&
            (header[3].toInt() and 0xFF) == 0x47 &&
            (header[4].toInt() and 0xFF) == 0x0D &&
            (header[5].toInt() and 0xFF) == 0x0A &&
            (header[6].toInt() and 0xFF) == 0x1A &&
            (header[7].toInt() and 0xFF) == 0x0A
        ) {
            return SniffedImageFormat.PNG
        }
        if (n >= 12) {
            val tag0 = String(header, 0, 4, Charsets.US_ASCII)
            val tag8 = String(header, 8, 4, Charsets.US_ASCII)
            if (tag0 == "RIFF" && tag8 == "WEBP") {
                return SniffedImageFormat.WEBP
            }
            val boxType = String(header, 4, 4, Charsets.US_ASCII)
            if (boxType == "ftyp") {
                val brand = tag8.lowercase(Locale.ROOT)
                if (brand in setOf("heic", "heix", "hevc", "hevx", "mif1", "msf1")) {
                    return SniffedImageFormat.HEIC
                }
            }
        }
        return null
    }

    private fun replaceFileExtension(filename: String, newExt: String): String {
        val dot = filename.lastIndexOf('.')
        val stem = if (dot > 0) filename.substring(0, dot) else filename
        return "$stem$newExt"
    }

    private fun getLowerExtension(filename: String): String {
        val dot = filename.lastIndexOf('.')
        return if (dot > 0) filename.substring(dot).lowercase(Locale.ROOT) else ""
    }

    private fun isBitmapAllBlack(bmp: Bitmap): Boolean {
        val w = bmp.width
        val h = bmp.height
        if (w <= 0 || h <= 0) return true
        val stepX = maxOf(1, w / 32)
        val stepY = maxOf(1, h / 32)
        var y = 0
        while (y < h) {
            var x = 0
            while (x < w) {
                val px = bmp.getPixel(x, y)
                val r = (px ushr 16) and 0xFF
                val g = (px ushr 8) and 0xFF
                val b = px and 0xFF
                if (r > 0 || g > 0 || b > 0) {
                    return false
                }
                x += stepX
            }
            y += stepY
        }
        return true
    }

    /**
     * Fast 64x64 native decode probe using Android's ImageDecoder.
     * - Normal 8-bit/HDR camera HEICs decode cleanly -> returns true (kept 100% lossless).
     * - Apple iOS 18/26 10-bit 4:4:4 / Rext HEIC screenshots throw DecodeException or decode black -> returns false.
     */
    private fun isHeicDecodableOnDevice(file: File): Boolean {
        var bmp: Bitmap? = null
        return try {
            val source = ImageDecoder.createSource(file)
            bmp = ImageDecoder.decodeBitmap(source) { decoder, _, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                decoder.setTargetSize(64, 64)
            }
            !isBitmapAllBlack(bmp)
        } catch (_: Throwable) {
            false
        } finally {
            bmp?.recycle()
        }
    }

    private fun decodeHeicFallbackLocal(file: File): Bitmap? {
        val bmp = runCatching {
            val opts = BitmapFactory.Options().apply {
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            BitmapFactory.decodeFile(file.absolutePath, opts)
        }.getOrNull() ?: return null
        if (isBitmapAllBlack(bmp)) {
            bmp.recycle()
            return null
        }
        return bmp
    }

    private fun formatWallClockExif(
        canonicalTakenAt: Long,
        tzOffsetSeconds: Int,
        explicitTzOffsetSeconds: Int? = null,
    ): Pair<String, String> {
        val effectiveTz = explicitTzOffsetSeconds ?: if (tzOffsetSeconds != 0) {
            tzOffsetSeconds
        } else {
            TimeZone.getDefault().getOffset(canonicalTakenAt * 1000L) / 1000
        }
        val shiftedMs = (canonicalTakenAt + effectiveTz.toLong()) * 1000L
        val cal = Calendar.getInstance(TimeZone.getTimeZone("UTC")).apply {
            timeInMillis = shiftedMs
        }
        val dtStr = String.format(
            Locale.US,
            "%04d:%02d:%02d %02d:%02d:%02d",
            cal.get(Calendar.YEAR),
            cal.get(Calendar.MONTH) + 1,
            cal.get(Calendar.DAY_OF_MONTH),
            cal.get(Calendar.HOUR_OF_DAY),
            cal.get(Calendar.MINUTE),
            cal.get(Calendar.SECOND),
        )
        val sign = if (effectiveTz >= 0) "+" else "-"
        val absSec = abs(effectiveTz)
        val tzH = absSec / 3600
        val tzM = (absSec % 3600) / 60
        val offsetStr = String.format(Locale.US, "%s%02d:%02d", sign, tzH, tzM)
        return dtStr to offsetStr
    }

    private fun isValidExifDate(value: String?): Boolean {
        val v = value?.trim() ?: return false
        return v.length >= 19 && !v.startsWith("0000:")
    }

    private fun copyOrPatchExifToJpeg(
        sourceOriginalFile: File?,
        targetJpegFile: File,
        canonicalTakenAt: Long,
        tzOffsetSeconds: Int,
        explicitTzOffsetSeconds: Int? = null,
    ): Boolean {
        return runCatching {
            val dst = ExifInterface(targetJpegFile.absolutePath)
            var hasOriginalDate = false
            if (sourceOriginalFile != null && sourceOriginalFile.exists()) {
                runCatching {
                    val src = ExifInterface(sourceOriginalFile.absolutePath)
                    val tagsToCopy = arrayOf(
                        ExifInterface.TAG_DATETIME_ORIGINAL,
                        ExifInterface.TAG_OFFSET_TIME_ORIGINAL,
                        ExifInterface.TAG_DATETIME_DIGITIZED,
                        ExifInterface.TAG_OFFSET_TIME_DIGITIZED,
                        ExifInterface.TAG_DATETIME,
                        ExifInterface.TAG_OFFSET_TIME,
                        ExifInterface.TAG_SUBSEC_TIME_ORIGINAL,
                        ExifInterface.TAG_MAKE,
                        ExifInterface.TAG_MODEL,
                        ExifInterface.TAG_GPS_LATITUDE,
                        ExifInterface.TAG_GPS_LATITUDE_REF,
                        ExifInterface.TAG_GPS_LONGITUDE,
                        ExifInterface.TAG_GPS_LONGITUDE_REF,
                        ExifInterface.TAG_GPS_ALTITUDE,
                        ExifInterface.TAG_GPS_ALTITUDE_REF,
                    )
                    for (tag in tagsToCopy) {
                        val value = src.getAttribute(tag)
                        if (!value.isNullOrBlank()) {
                            dst.setAttribute(tag, value)
                        }
                    }
                    hasOriginalDate = isValidExifDate(src.getAttribute(ExifInterface.TAG_DATETIME_ORIGINAL))
                }
            }
            if (!hasOriginalDate && canonicalTakenAt > 0L) {
                val (dtStr, offsetStr) = formatWallClockExif(
                    canonicalTakenAt,
                    tzOffsetSeconds,
                    explicitTzOffsetSeconds,
                )
                dst.setAttribute(ExifInterface.TAG_DATETIME_ORIGINAL, dtStr)
                dst.setAttribute(ExifInterface.TAG_DATETIME_DIGITIZED, dtStr)
                dst.setAttribute(ExifInterface.TAG_DATETIME, dtStr)
                dst.setAttribute(ExifInterface.TAG_OFFSET_TIME_ORIGINAL, offsetStr)
                dst.setAttribute(ExifInterface.TAG_OFFSET_TIME_DIGITIZED, offsetStr)
                dst.setAttribute(ExifInterface.TAG_OFFSET_TIME, offsetStr)
            }
            // Decoded bitmap is already oriented upright; ensure orientation tag won't rotate twice
            dst.setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL.toString())
            dst.saveAttributes()
            true
        }.getOrDefault(false)
    }

    /**
     * Pre-insert compatibility & metadata guard for pulled images (feature parity with HarmonyOS):
     * 1. Probes HEIC/HEIF files with a fast 64x64 native ImageDecoder check:
     *    - Decodable camera SDR/HDR HEICs stay 100% untouched lossless originals.
     *    - Undecodable/black-frame Apple HEICs (e.g. iOS 18/26 10-bit 4:4:4 screenshots) are
     *      automatically rescued via local SDR fallback or Immich server-rendered preview -> 95% JPG
     *      with original EXIF DateTimeOriginal & OffsetTimeOriginal preserved.
     * 2. Sniffs real file magic bytes to repair disguised extensions (e.g. QQ/WeChat JPEG saved as `.png`)
     *    and normalize missing/generic MIME types.
     * 3. Patches missing `DateTimeOriginal` on stub-EXIF JPEGs via AndroidX ExifInterface when enabled.
     */
    fun preparePulledImageIfNeeded(
        item: PullAssetItemDto,
        downloadedFile: File,
        downloadedSha1: String,
        alreadyExifPatched: Boolean,
        patchExif: Boolean,
        fetchServerHeicCompatJpgBytes: () -> ByteArray? = { null },
        fetchServerPreviewBytes: () -> ByteArray?,
    ): PreparedPullFile {
        if (item.mediaType.equals("VIDEO", ignoreCase = true)) {
            return PreparedPullFile(
                file = downloadedFile,
                filename = item.originalFilename,
                mimeType = item.mimeType,
                sha1Hex = downloadedSha1,
                exifPatched = alreadyExifPatched,
            )
        }

        val sniffed = sniffImageFormat(downloadedFile)
        val lowerExt = getLowerExtension(item.originalFilename)
        val declaredHeic = item.mimeType.contains("heic", ignoreCase = true) ||
            item.mimeType.contains("heif", ignoreCase = true) ||
            lowerExt == ".heic" || lowerExt == ".heif"
        val isActuallyNonHeic = sniffed != null && sniffed != SniffedImageFormat.HEIC
        val shouldProbeHeic = (sniffed == SniffedImageFormat.HEIC) || (declaredHeic && !isActuallyNonHeic)

        // 1. HEIC/HEIF decode probe & rescue
        if (shouldProbeHeic) {
            if (isHeicDecodableOnDevice(downloadedFile)) {
                val normalizedMime = if (item.mimeType.isBlank() ||
                    item.mimeType.equals("application/octet-stream", ignoreCase = true)
                ) {
                    "image/heic"
                } else {
                    item.mimeType
                }
                val normalizedName = if (lowerExt !in SniffedImageFormat.HEIC.validExts) {
                    replaceFileExtension(item.originalFilename, ".heic")
                } else {
                    item.originalFilename
                }
                return PreparedPullFile(
                    file = downloadedFile,
                    filename = normalizedName,
                    mimeType = normalizedMime,
                    sha1Hex = downloadedSha1,
                    exifPatched = alreadyExifPatched,
                )
            }

            // Undecodable on this device -> try (a) local fallback, (b) server full-res HEIC->JPG,
            // (c) Immich server preview as last resort.
            var rescueSource: String? = null
            var rescuedBmp: Bitmap? = decodeHeicFallbackLocal(downloadedFile)
            if (rescuedBmp != null) {
                rescueSource = "local"
            } else {
                val fullResJpg = runCatching { fetchServerHeicCompatJpgBytes() }.getOrNull()
                if (fullResJpg != null && fullResJpg.size >= 4 &&
                    (fullResJpg[0].toInt() and 0xFF) == 0xFF &&
                    (fullResJpg[1].toInt() and 0xFF) == 0xD8
                ) {
                    val jpgFile = File(downloadedFile.parentFile, "${item.immichAssetId}_rescued.jpg")
                    val ok = runCatching {
                        FileOutputStream(jpgFile).use { out ->
                            out.write(fullResJpg)
                            out.fd.sync()
                        }
                        copyOrPatchExifToJpeg(
                            sourceOriginalFile = downloadedFile,
                            targetJpegFile = jpgFile,
                            canonicalTakenAt = item.canonicalTakenAt,
                            tzOffsetSeconds = item.tzOffsetSeconds,
                            explicitTzOffsetSeconds = item.explicitTzOffsetSeconds,
                        )
                        true
                    }.getOrDefault(false)
                    if (ok) {
                        val newSha1 = computeFileSha1Hex(jpgFile)
                        val jpgFilename = replaceFileExtension(item.originalFilename, ".jpg")
                        return PreparedPullFile(
                            file = jpgFile,
                            filename = jpgFilename,
                            mimeType = "image/jpeg",
                            sha1Hex = newSha1,
                            exifPatched = true,
                            heicRescued = true,
                            heicRescueSource = "server",
                            extraTempFileToDelete = jpgFile,
                        )
                    } else {
                        jpgFile.delete()
                    }
                }

                val previewBytes = runCatching { fetchServerPreviewBytes() }.getOrNull()
                if (previewBytes != null && previewBytes.isNotEmpty()) {
                    val decoded = runCatching {
                        BitmapFactory.decodeByteArray(previewBytes, 0, previewBytes.size)
                    }.getOrNull()
                    if (decoded != null && !isBitmapAllBlack(decoded)) {
                        rescuedBmp = decoded
                        rescueSource = "server"
                    } else {
                        decoded?.recycle()
                    }
                }
            }

            val finalBmp = rescuedBmp
            if (finalBmp != null) {
                val jpgFile = File(downloadedFile.parentFile, "${item.immichAssetId}_rescued.jpg")
                try {
                    FileOutputStream(jpgFile).use { out ->
                        check(finalBmp.compress(Bitmap.CompressFormat.JPEG, 95, out)) {
                            "JPEG compress failed"
                        }
                        out.fd.sync()
                    }
                    finalBmp.recycle()

                    copyOrPatchExifToJpeg(
                        sourceOriginalFile = downloadedFile,
                        targetJpegFile = jpgFile,
                        canonicalTakenAt = item.canonicalTakenAt,
                        tzOffsetSeconds = item.tzOffsetSeconds,
                        explicitTzOffsetSeconds = item.explicitTzOffsetSeconds,
                    )
                    val newSha1 = computeFileSha1Hex(jpgFile)
                    val jpgFilename = replaceFileExtension(item.originalFilename, ".jpg")
                    return PreparedPullFile(
                        file = jpgFile,
                        filename = jpgFilename,
                        mimeType = "image/jpeg",
                        sha1Hex = newSha1,
                        exifPatched = true,
                        heicRescued = true,
                        heicRescueSource = rescueSource,
                        extraTempFileToDelete = jpgFile,
                    )
                } catch (_: Throwable) {
                    if (!finalBmp.isRecycled) finalBmp.recycle()
                    jpgFile.delete()
                }
            }
            // Rescue unavailable -> keep original HEIC file safely
            return PreparedPullFile(
                file = downloadedFile,
                filename = item.originalFilename,
                mimeType = if (item.mimeType.isBlank() || item.mimeType.equals("application/octet-stream", ignoreCase = true)) {
                    "image/heic"
                } else {
                    item.mimeType
                },
                sha1Hex = downloadedSha1,
                exifPatched = alreadyExifPatched,
            )
        }

        // 2. Non-HEIC: magic-byte disguised extension repair & missing/stub EXIF DateTimeOriginal patch
        var finalFilename = item.originalFilename
        var finalMime = item.mimeType
        var finalSha1 = downloadedSha1
        var finalPatched = alreadyExifPatched
        var repaired = false

        if (sniffed != null) {
            if (lowerExt !in sniffed.validExts) {
                finalFilename = replaceFileExtension(item.originalFilename, sniffed.preferredExt)
                finalMime = sniffed.mimeType
                repaired = true
            } else if (finalMime.isBlank() ||
                finalMime.equals("application/octet-stream", ignoreCase = true) ||
                !finalMime.equals(sniffed.mimeType, ignoreCase = true)
            ) {
                finalMime = sniffed.mimeType
            }
        }

        if (patchExif && sniffed == SniffedImageFormat.JPEG && item.canonicalTakenAt > 0L) {
            val needsDatePatch = runCatching {
                val exif = ExifInterface(downloadedFile.absolutePath)
                !isValidExifDate(exif.getAttribute(ExifInterface.TAG_DATETIME_ORIGINAL))
            }.getOrDefault(false)

            if (needsDatePatch) {
                val saved = runCatching {
                    val exif = ExifInterface(downloadedFile.absolutePath)
                    val (dtStr, offsetStr) = formatWallClockExif(
                        item.canonicalTakenAt,
                        item.tzOffsetSeconds,
                        item.explicitTzOffsetSeconds,
                    )
                    exif.setAttribute(ExifInterface.TAG_DATETIME_ORIGINAL, dtStr)
                    exif.setAttribute(ExifInterface.TAG_DATETIME_DIGITIZED, dtStr)
                    exif.setAttribute(ExifInterface.TAG_DATETIME, dtStr)
                    if (exif.getAttribute(ExifInterface.TAG_OFFSET_TIME_ORIGINAL).isNullOrBlank()) {
                        exif.setAttribute(ExifInterface.TAG_OFFSET_TIME_ORIGINAL, offsetStr)
                        exif.setAttribute(ExifInterface.TAG_OFFSET_TIME_DIGITIZED, offsetStr)
                        exif.setAttribute(ExifInterface.TAG_OFFSET_TIME, offsetStr)
                    }
                    exif.saveAttributes()
                    true
                }.getOrDefault(false)
                if (saved) {
                    finalSha1 = computeFileSha1Hex(downloadedFile)
                    finalPatched = true
                    repaired = true
                }
            }
        }

        return PreparedPullFile(
            file = downloadedFile,
            filename = finalFilename,
            mimeType = finalMime,
            sha1Hex = finalSha1,
            exifPatched = finalPatched,
            extOrExifRepaired = repaired,
        )
    }

    /**
     * Synthesizes a standards-compliant Android Motion Photo 1.0 JPEG (`*_MP.jpg` with XMP
     * `GCamera:MotionPhoto="1"` + `Container:Directory` + appended remuxed `.mp4`) when a pulled
     * image carries a companion Live Photo video (`live_photo_video_id`).
     *
     * - For JPEG stills: zero pixel re-encoding (losslessly injects Motion Photo XMP APP1 and appends MP4).
     * - For HEIC stills (e.g. iOS Live Photos): decodes via native ImageDecoder -> Q95 JPEG with full
     *   EXIF preserved so Google Photos, Xiaomi, Samsung, OPPO, and Vivo galleries all play it natively.
     * - On any unexpected error: returns [prepared] untouched so the still photo still syncs safely.
     */
    fun assembleAndroidMotionPhotoIfApplicable(
        item: PullAssetItemDto,
        prepared: PreparedPullFile,
        liveMp4File: File,
    ): PreparedPullFile {
        if (item.mediaType.equals("VIDEO", ignoreCase = true)) return prepared
        if (!liveMp4File.exists() || liveMp4File.length() <= 16L) return prepared

        val sniffed = sniffImageFormat(prepared.file)
        val extraTemps = ArrayList<File>()
        prepared.extraTempFileToDelete?.let { extraTemps.add(it) }
        extraTemps.addAll(prepared.extraTempFilesToDelete)

        var baseJpegFile: File? = null
        var tempConvertedJpg: File? = null

        try {
            when (sniffed) {
                SniffedImageFormat.JPEG -> {
                    baseJpegFile = prepared.file
                }
                SniffedImageFormat.HEIC -> {
                    // Convert decodable iOS Live Photo HEIC -> Q95 JPEG with full EXIF preserved
                    // for universal Android Motion Photo gallery playback.
                    val bmp = runCatching {
                        val src = ImageDecoder.createSource(prepared.file)
                        ImageDecoder.decodeBitmap(src) { decoder, _, _ ->
                            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                        }
                    }.getOrNull() ?: return prepared
                    val conv = File(prepared.file.parentFile, "${item.immichAssetId}_mp_base.jpg")
                    try {
                        FileOutputStream(conv).use { out ->
                            check(bmp.compress(Bitmap.CompressFormat.JPEG, 95, out)) { "JPEG compress failed" }
                            out.fd.sync()
                        }
                    } finally {
                        bmp.recycle()
                    }
                    copyOrPatchExifToJpeg(
                        sourceOriginalFile = prepared.file,
                        targetJpegFile = conv,
                        canonicalTakenAt = item.canonicalTakenAt,
                        tzOffsetSeconds = item.tzOffsetSeconds,
                        explicitTzOffsetSeconds = item.explicitTzOffsetSeconds,
                    )
                    tempConvertedJpg = conv
                    baseJpegFile = conv
                }
                else -> return prepared
            }

            val srcJpeg = baseJpegFile ?: return prepared
            val jpegBytes = srcJpeg.readBytes()
            val mp4Len = liveMp4File.length()
            val motionFile = File(prepared.file.parentFile, "${item.immichAssetId}_motion.jpg")

            val ok = writeAndroidMotionPhotoJpeg(jpegBytes, liveMp4File, mp4Len, motionFile)
            if (!ok) {
                motionFile.delete()
                tempConvertedJpg?.delete()
                return prepared
            }
            tempConvertedJpg?.delete()

            val newSha1 = computeFileSha1Hex(motionFile)
            val mpFilename = toMotionPhotoJpgFilename(prepared.filename)
            extraTemps.add(motionFile)

            return prepared.copy(
                file = motionFile,
                filename = mpFilename,
                mimeType = "image/jpeg",
                sha1Hex = newSha1,
                exifPatched = true,
                motionPhotoAssembled = true,
                extraTempFileToDelete = motionFile,
                extraTempFilesToDelete = extraTemps,
            )
        } catch (_: Throwable) {
            tempConvertedJpg?.delete()
            return prepared
        }
    }

    private fun toMotionPhotoJpgFilename(filename: String): String {
        val dot = filename.lastIndexOf('.')
        val stem = if (dot > 0) filename.substring(0, dot) else filename
        return if (stem.endsWith("MP", ignoreCase = true)) {
            "$stem.jpg"
        } else {
            "${stem}_MP.jpg"
        }
    }

    private fun buildMotionPhotoXmpApp1(mp4Length: Long): ByteArray {
        val xmpXml = buildString {
            append("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"ImmichMeshSync\">")
            append("<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">")
            append("<rdf:Description rdf:about=\"\"")
            append(" xmlns:GCamera=\"http://ns.google.com/photos/1.0/camera/\"")
            append(" xmlns:Container=\"http://ns.google.com/photos/1.0/container/\"")
            append(" xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\"")
            append(" GCamera:MotionPhoto=\"1\"")
            append(" GCamera:MotionPhotoVersion=\"1\"")
            append(" GCamera:MotionPhotoPresentationTimestampUs=\"-1\">")
            append("<Container:Directory><rdf:Seq>")
            append("<rdf:li rdf:parseType=\"Resource\">")
            append("<Container:Item Item:Mime=\"image/jpeg\" Item:Semantic=\"Primary\" Item:Length=\"0\" Item:Padding=\"0\"/>")
            append("</rdf:li>")
            append("<rdf:li rdf:parseType=\"Resource\">")
            append("<Container:Item Item:Mime=\"video/mp4\" Item:Semantic=\"MotionPhoto\" Item:Length=\"$mp4Length\" Item:Padding=\"0\"/>")
            append("</rdf:li>")
            append("</rdf:Seq></Container:Directory>")
            append("</rdf:Description></rdf:RDF></x:xmpmeta>")
        }
        val header = "http://ns.adobe.com/xap/1.0/\u0000".toByteArray(Charsets.US_ASCII)
        val xmlBytes = xmpXml.toByteArray(Charsets.UTF_8)
        val segLen = 2 + header.size + xmlBytes.size
        val out = ByteArray(2 + segLen)
        out[0] = 0xFF.toByte()
        out[1] = 0xE1.toByte()
        out[2] = ((segLen ushr 8) and 0xFF).toByte()
        out[3] = (segLen and 0xFF).toByte()
        System.arraycopy(header, 0, out, 4, header.size)
        System.arraycopy(xmlBytes, 0, out, 4 + header.size, xmlBytes.size)
        return out
    }

    /**
     * Walks JPEG segments cleanly to find the exact primary image EOI (`0xFF 0xD9`), strips any
     * stale MotionPhoto/MicroVideo XMP APP1, inserts the canonical Motion Photo 1.0 XMP APP1 right
     * after EXIF APP1 (preserving EXIF), and appends [mp4File] immediately after `0xFF 0xD9`.
     */
    private fun writeAndroidMotionPhotoJpeg(
        jpeg: ByteArray,
        mp4File: File,
        mp4Len: Long,
        outFile: File,
    ): Boolean {
        if (jpeg.size < 4 || (jpeg[0].toInt() and 0xFF) != 0xFF || (jpeg[1].toInt() and 0xFF) != 0xD8) {
            return false
        }
        val xmpPrefix = "http://ns.adobe.com/xap/1.0/\u0000".toByteArray(Charsets.US_ASCII)
        val xmpApp1 = buildMotionPhotoXmpApp1(mp4Len)

        var xmpWritten = false
        var foundEoi = false

        FileOutputStream(outFile).use { out ->
            out.write(0xFF)
            out.write(0xD8)

            var pos = 2
            while (pos < jpeg.size) {
                if ((jpeg[pos].toInt() and 0xFF) != 0xFF) {
                    return false
                }
                while (pos < jpeg.size && (jpeg[pos].toInt() and 0xFF) == 0xFF) {
                    pos++
                }
                if (pos >= jpeg.size) break
                val marker = jpeg[pos].toInt() and 0xFF
                pos++

                if (marker == 0xD9) {
                    if (!xmpWritten) {
                        out.write(xmpApp1)
                        xmpWritten = true
                    }
                    out.write(0xFF)
                    out.write(0xD9)
                    foundEoi = true
                    break
                }
                if (marker in 0xD0..0xD7 || marker == 0x01 || marker == 0x00) {
                    out.write(0xFF)
                    out.write(marker)
                    continue
                }
                if (pos + 2 > jpeg.size) return false
                val segLen = ((jpeg[pos].toInt() and 0xFF) shl 8) or (jpeg[pos + 1].toInt() and 0xFF)
                if (segLen < 2 || pos + segLen > jpeg.size) return false

                if (marker == 0xDA) {
                    // Start of Scan: ensure XMP APP1 is written before SOS
                    if (!xmpWritten) {
                        out.write(xmpApp1)
                        xmpWritten = true
                    }
                    // Write SOS header
                    out.write(0xFF)
                    out.write(0xDA)
                    out.write(jpeg, pos, segLen)
                    pos += segLen

                    // Walk entropy-coded scan bytes until next non-stuffed, non-RST marker
                    val scanStart = pos
                    while (pos < jpeg.size) {
                        if ((jpeg[pos].toInt() and 0xFF) == 0xFF) {
                            var nextPos = pos + 1
                            while (nextPos < jpeg.size && (jpeg[nextPos].toInt() and 0xFF) == 0xFF) {
                                nextPos++
                            }
                            if (nextPos >= jpeg.size) {
                                pos = jpeg.size
                                break
                            }
                            val nextMarker = jpeg[nextPos].toInt() and 0xFF
                            if (nextMarker == 0x00 || nextMarker in 0xD0..0xD7) {
                                // Byte-stuffed 0xFF or restart marker -> stay inside entropy scan
                                pos = nextPos + 1
                                continue
                            }
                            // Reached a real marker (EOI 0xD9 or another scan segment in progressive JPEG)
                            out.write(jpeg, scanStart, pos - scanStart)
                            break
                        }
                        pos++
                    }
                    if (pos >= jpeg.size) {
                        out.write(jpeg, scanStart, jpeg.size - scanStart)
                        break
                    }
                    continue
                }

                // Skip any stale MotionPhoto/MicroVideo XMP APP1 so we write a single clean directory
                var isStaleMotionXmp = false
                if (marker == 0xE1 && segLen > 2 + xmpPrefix.size) {
                    var matchesPrefix = true
                    for (k in xmpPrefix.indices) {
                        if (jpeg[pos + 2 + k] != xmpPrefix[k]) {
                            matchesPrefix = false
                            break
                        }
                    }
                    if (matchesPrefix) {
                        val bodyText = String(jpeg, pos + 2 + xmpPrefix.size, segLen - 2 - xmpPrefix.size, Charsets.UTF_8)
                        if (bodyText.contains("MotionPhoto") || bodyText.contains("MicroVideo")) {
                            isStaleMotionXmp = true
                        }
                    }
                }

                if (!isStaleMotionXmp) {
                    out.write(0xFF)
                    out.write(marker)
                    out.write(jpeg, pos, segLen)

                    // Insert our Motion Photo XMP right after EXIF APP1 (so EXIF remains first)
                    if (!xmpWritten && marker == 0xE1 && segLen >= 8 &&
                        jpeg[pos + 2] == 'E'.code.toByte() &&
                        jpeg[pos + 3] == 'x'.code.toByte() &&
                        jpeg[pos + 4] == 'i'.code.toByte() &&
                        jpeg[pos + 5] == 'f'.code.toByte()
                    ) {
                        out.write(xmpApp1)
                        xmpWritten = true
                    }
                }
                pos += segLen
            }

            if (!foundEoi) {
                return false
            }

            // Append the remuxed faststart MP4 bytes immediately after JPEG EOI
            FileInputStream(mp4File).use { mp4In ->
                val buf = ByteArray(128 * 1024)
                while (true) {
                    val n = mp4In.read(buf)
                    if (n <= 0) break
                    out.write(buf, 0, n)
                }
            }
            out.fd.sync()
        }
        return true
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
        overrideFilename: String = item.originalFilename,
        overrideMimeType: String = item.mimeType,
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
                val destFile = chooseUniqueDestFile(albumDir, overrideFilename)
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

                    val scannedUri = scanFileBlocking(destFile, overrideMimeType)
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
            put(MediaStore.MediaColumns.DISPLAY_NAME, overrideFilename)
            put(MediaStore.MediaColumns.MIME_TYPE, overrideMimeType)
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

    /**
     * Reconciles a single already-synced local MediaStore asset's folder (`RELATIVE_PATH`)
     * to match its updated cloud Immich album without changing MediaStore `_id` (`local_id`).
     *
     * Returns `"moved"`, `"unchanged"`, `"missing"`, or `"skipped"` (e.g. owned by another app
     * under Android Scoped Storage where MediaProvider forbids moving `RELATIVE_PATH`).
     */
    fun reconcileLocalAlbum(
        localId: String,
        desiredAlbum: String,
        isVideo: Boolean,
        canonicalTakenAtSec: Long,
        defaultAlbumName: String = "Camera",
    ): String {
        val cleanDesired = desiredAlbum.trim()
        if (cleanDesired.isEmpty()) return "unchanged"
        val (collection, rowId) = parseLocalId(localId) ?: return "missing"
        val uri = ContentUris.withAppendedId(collection, rowId)

        var currentRelPath: String? = null
        val proj = arrayOf(MediaStore.MediaColumns.RELATIVE_PATH)
        resolver.query(uri, proj, null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                currentRelPath = c.getString(0) ?: ""
            }
        }
        val curRaw = currentRelPath ?: return "missing"
        val curNorm = curRaw.trim('/')

        val (rootDir, targetAlbum) = resolveTargetAlbumDir(cleanDesired, defaultAlbumName)
        val scopedRoot = if (isVideo && rootDir == Environment.DIRECTORY_PICTURES) {
            Environment.DIRECTORY_MOVIES
        } else {
            rootDir
        }
        val primaryNorm = "$rootDir/$targetAlbum"
        val scopedNorm = "$scopedRoot/$targetAlbum"
        if (curNorm.equals(primaryNorm, ignoreCase = true) ||
            curNorm.equals(scopedNorm, ignoreCase = true)
        ) {
            return "unchanged"
        }

        val targetRelPath = "$scopedNorm/"
        val movedRows = runCatching {
            val cv = ContentValues().apply {
                put(MediaStore.MediaColumns.RELATIVE_PATH, targetRelPath)
            }
            resolver.update(uri, cv, null, null)
        }.getOrDefault(0)

        if (movedRows <= 0) {
            return "skipped"
        }

        // Preserve original capture mtime & DATE_TAKEN after MediaStore folder move (best-effort)
        if (canonicalTakenAtSec > 0L) {
            val takenMs = canonicalTakenAtSec * 1000L
            runCatching {
                queryPathAndModSec(uri)?.first?.let { newPath ->
                    val movedFile = File(newPath)
                    if (movedFile.exists()) {
                        movedFile.setLastModified(takenMs)
                    }
                }
                val cvDate = ContentValues().apply {
                    put(MediaStore.MediaColumns.DATE_TAKEN, takenMs)
                }
                resolver.update(uri, cvDate, null, null)
            }
        }
        return "moved"
    }

    /**
     * Resolves a coordinator `local_id` (`img:<id>` or `vid:<id>`) into its MediaStore content URI.
     */
    fun resolveLocalMediaUri(localId: String): Uri? {
        val (collection, rowId) = parseLocalId(localId) ?: return null
        return ContentUris.withAppendedId(collection, rowId)
    }

    /**
     * Builds a single system batch-delete confirmation IntentSender on Android 11+ (API 30+)
     * for all currently existing MediaStore URIs in [localIds].
     */
    fun createSystemDeleteIntentSender(localIds: List<String>): android.content.IntentSender? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
        val uris = localIds.mapNotNull { lid ->
            val uri = resolveLocalMediaUri(lid) ?: return@mapNotNull null
            if (queryPathAndModSec(uri) != null) uri else null
        }
        if (uris.isEmpty()) return null
        return MediaStore.createDeleteRequest(resolver, uris).intentSender
    }

    /**
     * Deletes local MediaStore items directly (used on Android 10 or for already-missing entries).
     * Returns the list of `localId`s that were deleted or no longer exist locally.
     */
    fun deleteLocalMediaDirect(localIds: List<String>): List<String> {
        val cleaned = mutableListOf<String>()
        for (lid in localIds) {
            val uri = resolveLocalMediaUri(lid)
            if (uri == null) {
                cleaned.add(lid)
                continue
            }
            val info = queryPathAndModSec(uri)
            if (info == null) {
                cleaned.add(lid)
                continue
            }
            val rows = runCatching { resolver.delete(uri, null, null) }.getOrDefault(0)
            if (rows > 0) {
                cleaned.add(lid)
            } else if (hasAllFilesAccess()) {
                val f = File(info.first)
                if (!f.exists() || f.delete()) {
                    cleaned.add(lid)
                }
            }
        }
        return cleaned
    }

    /**
     * Returns the subset of [localIds] that no longer exist in MediaStore (used after the
     * Android 11+ system delete dialog completes to verify which items were removed).
     */
    fun filterRemovedLocalIds(localIds: List<String>): List<String> {
        return localIds.filter { lid ->
            val uri = resolveLocalMediaUri(lid) ?: return@filter true
            queryPathAndModSec(uri) == null
        }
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
