package com.immichmeshsync.android

import android.content.Context
import android.os.Build
import java.util.UUID

enum class ThemeMode(val label: String) {
    SYSTEM("跟随系统"),
    LIGHT("浅色"),
    DARK("深色"),
}

data class SyncSettings(
    val serverUrl: String = "http://192.168.1.100:8090",
    val syncToken: String = "",
    val deviceId: String = "",
    val deviceName: String = Build.MODEL ?: "Android",
    val hashConcurrency: Int = 6,
    val smallUploadConcurrency: Int = 8,
    val largeUploadConcurrency: Int = 2,
    val downloadConcurrency: Int = 8,
    val largeFileThresholdMb: Int = 50,
    val pullBatchSize: Int = 100,
    val maxRetries: Int = 3,
    val patchExifForNonExifJpeg: Boolean = true,
    val keepScreenOn: Boolean = true,
    val defaultUnassignedAlbum: String = "Camera",
    val syncAlbumsOnUpload: Boolean = true,
    val dynamicColor: Boolean = true,
    val themeMode: ThemeMode = ThemeMode.SYSTEM,
) {
    val largeFileThresholdBytes: Long
        get() = largeFileThresholdMb.toLong() * 1024L * 1024L

    val maxNetworkConcurrency: Int
        get() = maxOf(smallUploadConcurrency + largeUploadConcurrency, downloadConcurrency, 8)
}

class SettingsStore(context: Context) {
    private val prefs = context.getSharedPreferences("immich_mesh_sync", Context.MODE_PRIVATE)

    fun load(): SyncSettings {
        val deviceId = prefs.getString("device_id", null) ?: run {
            val id = "android-${UUID.randomUUID().toString().take(8)}"
            prefs.edit().putString("device_id", id).apply()
            id
        }
        val themeStr = prefs.getString("theme_mode", ThemeMode.SYSTEM.name) ?: ThemeMode.SYSTEM.name
        val themeMode = ThemeMode.entries.firstOrNull { it.name == themeStr } ?: ThemeMode.SYSTEM

        return SyncSettings(
            serverUrl = prefs.getString("server_url", "http://192.168.1.100:8090")!!,
            syncToken = prefs.getString("sync_token", "")!!,
            deviceId = deviceId,
            deviceName = prefs.getString("device_name", Build.MODEL) ?: "Android",
            hashConcurrency = prefs.getInt("hash_concurrency", 6).coerceIn(2, 12),
            smallUploadConcurrency = prefs.getInt("small_upload_concurrency", 8).coerceIn(2, 16),
            largeUploadConcurrency = prefs.getInt("large_upload_concurrency", 2).coerceIn(1, 4),
            downloadConcurrency = prefs.getInt("download_concurrency", 8).coerceIn(2, 16),
            largeFileThresholdMb = prefs.getInt("large_file_threshold_mb", 50).coerceIn(10, 500),
            pullBatchSize = prefs.getInt("pull_batch_size", 100).coerceIn(20, 500),
            maxRetries = prefs.getInt("max_retries", 3).coerceIn(0, 5),
            patchExifForNonExifJpeg = prefs.getBoolean("patch_exif", true),
            keepScreenOn = prefs.getBoolean("keep_screen_on", true),
            defaultUnassignedAlbum = prefs.getString("default_unassigned_album", "Camera") ?: "Camera",
            syncAlbumsOnUpload = prefs.getBoolean("sync_albums_on_upload", true),
            dynamicColor = prefs.getBoolean("dynamic_color", true),
            themeMode = themeMode,
        )
    }

    fun save(s: SyncSettings) {
        prefs.edit()
            .putString("server_url", s.serverUrl.trim())
            .putString("sync_token", s.syncToken.trim())
            .putString("device_id", s.deviceId)
            .putString("device_name", s.deviceName.trim())
            .putInt("hash_concurrency", s.hashConcurrency.coerceIn(2, 12))
            .putInt("small_upload_concurrency", s.smallUploadConcurrency.coerceIn(2, 16))
            .putInt("large_upload_concurrency", s.largeUploadConcurrency.coerceIn(1, 4))
            .putInt("download_concurrency", s.downloadConcurrency.coerceIn(2, 16))
            .putInt("large_file_threshold_mb", s.largeFileThresholdMb.coerceIn(10, 500))
            .putInt("pull_batch_size", s.pullBatchSize.coerceIn(20, 500))
            .putInt("max_retries", s.maxRetries.coerceIn(0, 5))
            .putBoolean("patch_exif", s.patchExifForNonExifJpeg)
            .putBoolean("keep_screen_on", s.keepScreenOn)
            .putString("default_unassigned_album", s.defaultUnassignedAlbum.trim().ifEmpty { "Camera" })
            .putBoolean("sync_albums_on_upload", s.syncAlbumsOnUpload)
            .putBoolean("dynamic_color", s.dynamicColor)
            .putString("theme_mode", s.themeMode.name)
            .apply()
    }
}
