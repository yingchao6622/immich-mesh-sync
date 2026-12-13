package com.immichmeshsync.android

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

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

    private val alias = "mesh.sync.v1"

    private fun secretKey(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(alias, null) as? SecretKey)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return generator.generateKey()
    }

    private fun encrypt(token: String): String {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        check(cipher.iv.size == 12)
        return Base64.encodeToString(cipher.iv + cipher.doFinal(token.toByteArray()), Base64.NO_WRAP)
    }

    private fun loadToken(): String {
        val encoded = prefs.getString("encrypted_token", null)
        if (encoded == null) {
            val old = prefs.getString("sync_token", null) ?: return ""
            runCatching {
                prefs.edit().putString("encrypted_token", encrypt(old)).remove("sync_token").commit()
            }
            return old
        }
        return runCatching {
            val bytes = Base64.decode(encoded, Base64.NO_WRAP)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, secretKey(), GCMParameterSpec(128, bytes, 0, 12))
            String(cipher.doFinal(bytes, 12, bytes.size - 12), Charsets.UTF_8)
        }.getOrDefault("")
    }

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
            syncToken = loadToken(),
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

    fun save(s: SyncSettings): Boolean {
        val token = s.syncToken.trim()
        val encrypted = if (token.isEmpty()) null else runCatching { encrypt(token) }.getOrNull() ?: return false
        prefs.edit()
            .putString("server_url", s.serverUrl.trim())
            .putString("encrypted_token", encrypted)
            .remove("sync_token")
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
        return true
    }
}
