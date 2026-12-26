package com.immichmeshsync.android

import android.content.Context
import android.graphics.BitmapFactory
import android.net.Uri
import android.util.LruCache
import android.util.Size
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.BrokenImage
import androidx.compose.material.icons.rounded.PhotoLibrary
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.io.File

/**
 * Lightweight, OOM-safe thumbnail loader with in-memory LruCache + disk cache.
 * Supports both authenticated remote coordinator thumbnails and local MediaStore URIs (photos & videos).
 */
class ThumbnailLoader(
    private val context: Context,
    private val api: CoordinatorApi,
) {
    private val cacheDir: File = File(context.cacheDir, "thumb_cache").apply { mkdirs() }
    private val netSemaphore = Semaphore(10)
    private val localSemaphore = Semaphore(6)
    private val writesSinceTrim = java.util.concurrent.atomic.AtomicInteger(0)
    private val isTrimming = java.util.concurrent.atomic.AtomicBoolean(false)

    // 48 MiB memory budget measured in KiB
    private val memoryCache = object : LruCache<String, ImageBitmap>(48 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap): Int {
            return ((value.width.toLong() * value.height.toLong() * 4L) / 1024L)
                .toInt()
                .coerceAtLeast(1)
        }
    }

    private fun maybeTrimDiskCache() {
        if (writesSinceTrim.incrementAndGet() < 25) return
        if (!isTrimming.compareAndSet(false, true)) return
        writesSinceTrim.set(0)
        try {
            val files = cacheDir.listFiles() ?: return
            var totalBytes = 0L
            for (f in files) {
                if (f.isFile) totalBytes += f.length()
            }
            if (totalBytes <= MAX_DISK_CACHE_BYTES) return
            val sorted = files.filter { it.isFile }.sortedBy { it.lastModified() }
            for (f in sorted) {
                if (totalBytes <= TRIM_TARGET_DISK_BYTES) break
                val len = f.length()
                if (runCatching { f.delete() }.getOrDefault(false)) {
                    totalBytes -= len
                }
            }
        } finally {
            isTrimming.set(false)
        }
    }

    fun getMemoryCached(key: String): ImageBitmap? = memoryCache.get(key)

    suspend fun loadRemote(assetId: String, size: String = "thumbnail"): ImageBitmap? {
        val cacheKey = "remote:${size}:$assetId"
        memoryCache.get(cacheKey)?.let { return it }

        return withContext(Dispatchers.IO) {
            val safeName = "${size}_${assetId.replace(Regex("[^a-zA-Z0-9_-]"), "_")}.bin"
            val diskFile = File(cacheDir, safeName)

            val bytes: ByteArray = if (diskFile.exists() && diskFile.length() > 0L) {
                val now = System.currentTimeMillis()
                if (now - diskFile.lastModified() > 60_000L) {
                    runCatching { diskFile.setLastModified(now) }
                }
                runCatching { diskFile.readBytes() }.getOrNull()
            } else {
                null
            } ?: netSemaphore.withPermit {
                val fetched = runCatching { api.fetchThumbnailBytes(assetId, size) }.getOrNull()
                if (fetched != null && fetched.isNotEmpty()) {
                    runCatching {
                        diskFile.writeBytes(fetched)
                        maybeTrimDiskCache()
                    }
                }
                fetched
            } ?: return@withContext null

            val bmp = decodeScaledBitmap(bytes, if (size == "preview") 1440 else 360)
                ?: return@withContext null
            val img = bmp.asImageBitmap()
            memoryCache.put(cacheKey, img)
            img
        }
    }

    companion object {
        private const val MAX_DISK_CACHE_BYTES: Long = 512L * 1024L * 1024L
        private const val TRIM_TARGET_DISK_BYTES: Long = 400L * 1024L * 1024L
    }

    suspend fun loadLocal(uri: Uri, targetPx: Int = 360): ImageBitmap? {
        val cacheKey = "local:${targetPx}:$uri"
        memoryCache.get(cacheKey)?.let { return it }

        return withContext(Dispatchers.IO) {
            localSemaphore.withPermit {
                val bmp = runCatching {
                    context.contentResolver.loadThumbnail(uri, Size(targetPx, targetPx), null)
                }.getOrNull() ?: return@withPermit null
                val img = bmp.asImageBitmap()
                memoryCache.put(cacheKey, img)
                img
            }
        }
    }

    private fun decodeScaledBitmap(bytes: ByteArray, maxDim: Int): android.graphics.Bitmap? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) {
            return BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
        }
        var sample = 1
        while (bounds.outWidth / (sample * 2) >= maxDim && bounds.outHeight / (sample * 2) >= maxDim) {
            sample *= 2
        }
        val opts = BitmapFactory.Options().apply { inSampleSize = sample }
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
    }
}

@Composable
fun RemoteThumbnailImage(
    loader: ThumbnailLoader,
    assetId: String?,
    contentDescription: String?,
    modifier: Modifier = Modifier,
    size: String = "thumbnail",
    contentScale: ContentScale = ContentScale.Crop,
) {
    val cacheKey = assetId?.let { "remote:$size:$it" }
    var image by remember(cacheKey) {
        mutableStateOf(cacheKey?.let { loader.getMemoryCached(it) })
    }
    var failed by remember(cacheKey) { mutableStateOf(false) }

    LaunchedEffect(assetId, size, loader) {
        if (assetId.isNullOrBlank()) {
            image = null
            failed = true
            return@LaunchedEffect
        }
        if (image == null) {
            failed = false
            val loaded = loader.loadRemote(assetId, size)
            image = loaded
            failed = loaded == null
        }
    }

    val current = image
    if (current != null) {
        Image(
            bitmap = current,
            contentDescription = contentDescription,
            contentScale = contentScale,
            modifier = modifier,
        )
    } else {
        Box(
            modifier = modifier.background(MaterialTheme.colorScheme.surfaceContainerHighest),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = if (failed) Icons.Rounded.BrokenImage else Icons.Rounded.PhotoLibrary,
                contentDescription = null,
                modifier = Modifier.size(28.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f),
            )
        }
    }
}

@Composable
fun LocalThumbnailImage(
    loader: ThumbnailLoader,
    uri: Uri?,
    contentDescription: String?,
    modifier: Modifier = Modifier,
    targetPx: Int = 360,
    contentScale: ContentScale = ContentScale.Crop,
) {
    val cacheKey = uri?.let { "local:$targetPx:$it" }
    var image by remember(cacheKey) {
        mutableStateOf(cacheKey?.let { loader.getMemoryCached(it) })
    }
    var failed by remember(cacheKey) { mutableStateOf(false) }

    LaunchedEffect(uri, targetPx, loader) {
        if (uri == null) {
            image = null
            failed = true
            return@LaunchedEffect
        }
        if (image == null) {
            failed = false
            val loaded = loader.loadLocal(uri, targetPx)
            image = loaded
            failed = loaded == null
        }
    }

    val current = image
    if (current != null) {
        Image(
            bitmap = current,
            contentDescription = contentDescription,
            contentScale = contentScale,
            modifier = modifier,
        )
    } else {
        Box(
            modifier = modifier.background(MaterialTheme.colorScheme.surfaceContainerHighest),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = if (failed) Icons.Rounded.BrokenImage else Icons.Rounded.PhotoLibrary,
                contentDescription = null,
                modifier = Modifier.size(28.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f),
            )
        }
    }
}
