package com.immichmeshsync.android

import android.Manifest
import android.content.Context
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.UUID

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val prefs = getSharedPreferences("immich_mesh_sync", Context.MODE_PRIVATE)
        val defaultDeviceId = prefs.getString("device_id", null) ?: run {
            val id = "android-${UUID.randomUUID().toString().take(8)}"
            prefs.edit().putString("device_id", id).apply()
            id
        }

        val gallery = GalleryRepository(applicationContext)
        val runner = SyncRunner(applicationContext, gallery)

        setContent {
            MaterialTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    SyncScreen(
                        initialUrl = prefs.getString("server_url", "http://192.168.1.100:8090")!!,
                        initialToken = prefs.getString("sync_token", "")!!,
                        deviceId = defaultDeviceId,
                        initialDeviceName = prefs.getString("device_name", Build.MODEL) ?: "Android",
                        onSaveConfig = { url, token, name ->
                            prefs.edit()
                                .putString("server_url", url)
                                .putString("sync_token", token)
                                .putString("device_name", name)
                                .apply()
                        },
                        onKeepScreenOn = { keepOn ->
                            runOnUiThread {
                                if (keepOn) {
                                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                                } else {
                                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                                }
                            }
                        },
                        runner = runner,
                    )
                }
            }
        }
    }
}

private data class PendingDeleteDialog(
    val count: Int,
    val reason: String?,
    val deferred: CompletableDeferred<Boolean>,
)

@Composable
private fun SyncScreen(
    initialUrl: String,
    initialToken: String,
    deviceId: String,
    initialDeviceName: String,
    onSaveConfig: (String, String, String) -> Unit,
    onKeepScreenOn: (Boolean) -> Unit,
    runner: SyncRunner,
) {
    var serverUrl by remember { mutableStateOf(initialUrl) }
    var syncToken by remember { mutableStateOf(initialToken) }
    var deviceName by remember { mutableStateOf(initialDeviceName) }
    var patchExif by remember { mutableStateOf(true) }
    var syncing by remember { mutableStateOf(false) }
    var pendingDialog by remember { mutableStateOf<PendingDeleteDialog?>(null) }
    val logs = remember { mutableStateListOf<String>() }
    val scope = rememberCoroutineScope()

    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { granted ->
        val allOk = granted.values.all { it }
        logs.add(if (allOk) "媒体权限已授予" else "⚠️ 请授予照片与视频访问权限后再同步")
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text("Immich Mesh Sync (Android)", style = MaterialTheme.typography.headlineSmall)
        Text("设备 ID: $deviceId", style = MaterialTheme.typography.bodySmall)

        OutlinedTextField(
            value = serverUrl,
            onValueChange = { serverUrl = it },
            label = { Text("Coordinator 地址") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = syncToken,
            onValueChange = { syncToken = it },
            label = { Text("SYNC_TOKEN") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = deviceName,
            onValueChange = { deviceName = it },
            label = { Text("设备名称") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )

        Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(checked = patchExif, onCheckedChange = { patchExif = it })
            Text("拉取无 EXIF 的 JPG 时由服务端无损补写拍摄时间头")
        }

        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Button(
                enabled = !syncing,
                onClick = {
                    val perms = if (Build.VERSION.SDK_INT >= 33) {
                        arrayOf(
                            Manifest.permission.READ_MEDIA_IMAGES,
                            Manifest.permission.READ_MEDIA_VIDEO,
                        )
                    } else {
                        arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
                    }
                    permissionLauncher.launch(perms)
                },
            ) {
                Text("申请相册权限")
            }

            Button(
                enabled = !syncing,
                onClick = {
                    onSaveConfig(serverUrl.trim(), syncToken.trim(), deviceName.trim())
                    syncing = true
                    onKeepScreenOn(true)
                    logs.clear()
                    scope.launch {
                        try {
                            runner.runFullSync(
                                cfg = SyncConfig(
                                    serverUrl = serverUrl.trim(),
                                    token = syncToken.trim(),
                                    deviceId = deviceId,
                                    deviceName = deviceName.trim(),
                                    patchExifForNonExifJpeg = patchExif,
                                ),
                                onLog = { msg -> scope.launch(kotlinx.coroutines.Dispatchers.Main) { logs.add(msg) } },
                                onConfirmDeletes = { candidates, reason ->
                                    val def = CompletableDeferred<Boolean>()
                                    kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.Main) {
                                        pendingDialog = PendingDeleteDialog(
                                            count = candidates.size,
                                            reason = reason,
                                            deferred = def,
                                        )
                                    }
                                    val choice = def.await()
                                    kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.Main) {
                                        pendingDialog = null
                                    }
                                    choice
                                },
                            )
                        } catch (t: Throwable) {
                            logs.add("❌ 同步出错：${t.message}")
                        } finally {
                            syncing = false
                            onKeepScreenOn(false)
                        }
                    }
                },
            ) {
                Text(if (syncing) "同步中（屏幕常亮）..." else "一键同步")
            }
        }

        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(
                enabled = !syncing,
                onClick = {
                    onSaveConfig(serverUrl.trim(), syncToken.trim(), deviceName.trim())
                    syncing = true
                    logs.add("正在检测 Coordinator 与 Immich 连接...")
                    scope.launch {
                        try {
                            val h = withContext(Dispatchers.IO) {
                                CoordinatorApi(serverUrl.trim(), syncToken.trim()).healthCheck()
                            }
                            logs.add(
                                "✅ 连接正常：Immich ${if (h.immichReachable) "在线 (${h.immichVersion ?: "?"})" else "不可达"}，" +
                                    "已索引资产 ${h.trackedAssets} 项，" +
                                    "留存相册 ${if (h.retentionAlbumId != null) "已就绪" else "未就绪"}"
                            )
                        } catch (t: Throwable) {
                            logs.add("❌ 连接检测失败：${t.message}")
                        } finally {
                            syncing = false
                        }
                    }
                },
            ) {
                Text("连接检测")
            }

            OutlinedButton(
                enabled = !syncing,
                onClick = {
                    onSaveConfig(serverUrl.trim(), syncToken.trim(), deviceName.trim())
                    syncing = true
                    onKeepScreenOn(true)
                    logs.add("正在从 Immich 导入历史图库索引（不改动原图）...")
                    scope.launch {
                        try {
                            val b = withContext(Dispatchers.IO) {
                                CoordinatorApi(serverUrl.trim(), syncToken.trim()).bootstrapImmich()
                            }
                            logs.add(
                                "✅ 历史库导入完成：共处理 ${b.importedOrUpdated} 项" +
                                    "（活跃 ${b.activeCount} / 归档留存 ${b.archivedCount}），现在可点「一键同步」拉取"
                            )
                        } catch (t: Throwable) {
                            logs.add("❌ 导入历史库失败：${t.message}")
                        } finally {
                            syncing = false
                            onKeepScreenOn(false)
                        }
                    }
                },
            ) {
                Text("导入 Immich 历史库")
            }
        }

        Spacer(modifier = Modifier.height(4.dp))
        Text("同步日志：", style = MaterialTheme.typography.titleSmall)
        LazyColumn(modifier = Modifier.weight(1f)) {
            items(logs) { line ->
                Text(line, style = MaterialTheme.typography.bodySmall)
            }
        }
    }

    pendingDialog?.let { dlg ->
        AlertDialog(
            onDismissRequest = { dlg.deferred.complete(false) },
            title = { Text("删除熔断确认") },
            text = {
                Text(
                    "检测到本机有 ${dlg.count} 张已同步照片消失。\n" +
                        (dlg.reason ?: "确认将其在 Immich 移入留存相册吗？（原图不会物理删除）")
                )
            },
            confirmButton = {
                TextButton(onClick = { dlg.deferred.complete(true) }) {
                    Text("确认移入留存区")
                }
            },
            dismissButton = {
                TextButton(onClick = { dlg.deferred.complete(false) }) {
                    Text("取消")
                }
            },
        )
    }
}
