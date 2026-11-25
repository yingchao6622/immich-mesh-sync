package com.immichmeshsync.android

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.CloudDone
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.CloudSync
import androidx.compose.material.icons.rounded.CloudUpload
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.DeleteSweep
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Preview
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Speed
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.rounded.Sync
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)

        val settingsStore = SettingsStore(applicationContext)
        val gallery = GalleryRepository(applicationContext)
        val runner = SyncRunner(applicationContext, gallery)

        setContent {
            var settings by remember { mutableStateOf(settingsStore.load()) }

            ImmichMeshSyncTheme(
                themeMode = settings.themeMode,
                dynamicColor = settings.dynamicColor,
            ) {
                ImmichMeshSyncApp(
                    settings = settings,
                    onSettingsChange = { updated ->
                        settings = updated
                        settingsStore.save(updated)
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

private enum class AppTab(val label: String, val icon: ImageVector) {
    SYNC("同步", Icons.Rounded.Sync),
    PREVIEW("预览", Icons.Rounded.Preview),
    LOGS("日志", Icons.Rounded.Terminal),
    SETTINGS("设置", Icons.Rounded.Settings),
}

private data class PendingDeleteDialog(
    val count: Int,
    val reason: String?,
    val deferred: CompletableDeferred<Boolean>,
)

private fun nowTimeStr(): String =
    SimpleDateFormat("HH:mm:ss", Locale.getDefault()).format(Date())

private fun formatEpochDate(epochSec: Long): String {
    if (epochSec <= 0L) return "未知日期"
    return SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault()).format(Date(epochSec * 1000L))
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ImmichMeshSyncApp(
    settings: SyncSettings,
    onSettingsChange: (SyncSettings) -> Unit,
    onKeepScreenOn: (Boolean) -> Unit,
    runner: SyncRunner,
) {
    var currentTab by remember { mutableStateOf(AppTab.SYNC) }
    var syncPlan by remember { mutableStateOf<SyncPlan?>(null) }
    var syncOptions by remember { mutableStateOf(SyncOptions()) }
    var healthInfo by remember { mutableStateOf<HealthResponse?>(null) }
    var activeJob by remember { mutableStateOf<Job?>(null) }
    var isScanning by remember { mutableStateOf(false) }
    var isSyncRunning by remember { mutableStateOf(false) }
    var toolBusy by remember { mutableStateOf(false) }
    var pendingDialog by remember { mutableStateOf<PendingDeleteDialog?>(null) }
    val logs = remember { mutableStateListOf<String>() }
    val progress by runner.progress.collectAsState()
    val isPausedRequested by runner.controller.isPaused.collectAsState()
    val scope = rememberCoroutineScope()

    val isSyncActive = isSyncRunning
    val isBusy = isSyncRunning || isScanning || toolBusy

    fun appendLog(msg: String) {
        scope.launch(Dispatchers.Main) {
            logs.add("[${nowTimeStr()}] $msg")
            if (logs.size > 1000) {
                logs.removeAt(0)
            }
        }
    }

    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { granted ->
        val allOk = granted.values.all { it }
        appendLog(if (allOk) "✅ 媒体权限已授予" else "⚠️ 请授予照片与视频访问权限后再同步")
    }

    fun requestGalleryPermissions() {
        val perms = if (Build.VERSION.SDK_INT >= 33) {
            arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.READ_MEDIA_VIDEO,
            )
        } else {
            arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
        }
        permissionLauncher.launch(perms)
    }

    fun triggerScanPreview(jumpToPreview: Boolean) {
        if (isBusy) return
        isScanning = true
        activeJob = scope.launch {
            if (settings.keepScreenOn) onKeepScreenOn(true)
            try {
                val plan = runner.scanAndPreview(settings, onLog = ::appendLog)
                syncPlan = plan
                syncOptions = syncOptions.copy(selectedPullAlbums = null)
                if (jumpToPreview) {
                    currentTab = AppTab.PREVIEW
                }
            } catch (t: Throwable) {
                appendLog("❌ 扫描预览失败：${t.message}")
            } finally {
                isScanning = false
                activeJob = null
                onKeepScreenOn(false)
            }
        }
    }

    fun triggerExecuteSync(useExistingPlan: SyncPlan?, options: SyncOptions) {
        if (isBusy) return
        isSyncRunning = true
        currentTab = AppTab.SYNC
        activeJob = scope.launch {
            if (settings.keepScreenOn) onKeepScreenOn(true)
            try {
                runner.executeSync(
                    settings = settings,
                    options = options,
                    existingPlan = useExistingPlan,
                    onLog = ::appendLog,
                    onConfirmDeletes = { candidates, reason ->
                        val def = CompletableDeferred<Boolean>()
                        withContext(Dispatchers.Main) {
                            pendingDialog = PendingDeleteDialog(
                                count = candidates.size,
                                reason = reason,
                                deferred = def,
                            )
                        }
                        val choice = def.await()
                        withContext(Dispatchers.Main) {
                            pendingDialog = null
                        }
                        choice
                    },
                )
                // Clear stale plan after completion so next preview reflects latest state
                syncPlan = null
            } finally {
                isSyncRunning = false
                activeJob = null
                onKeepScreenOn(false)
            }
        }
    }

    fun triggerHealthCheck() {
        if (isBusy) return
        toolBusy = true
        appendLog("🔍 检测 Coordinator 与 Immich 连接...")
        scope.launch {
            try {
                val h = withContext(Dispatchers.IO) {
                    CoordinatorApi(settings.serverUrl, settings.syncToken, settings.maxNetworkConcurrency)
                        .healthCheck()
                }
                healthInfo = h
                appendLog(
                    "✅ 连接正常：Immich ${if (h.immichReachable) "在线 (${h.immichVersion ?: "?"})" else "不可达"}，" +
                        "已索引 ${h.trackedAssets} 项，留存相册 ${if (h.retentionAlbumId != null) "已就绪" else "未就绪"}"
                )
            } catch (t: Throwable) {
                appendLog("❌ 连接检测失败：${t.message}")
            } finally {
                toolBusy = false
            }
        }
    }

    fun triggerBootstrap() {
        if (isBusy) return
        toolBusy = true
        if (settings.keepScreenOn) onKeepScreenOn(true)
        appendLog("📚 正在从 Immich 导入历史图库索引（含真实文件名/大小/EXIF/SHA-1）...")
        scope.launch {
            try {
                val b = withContext(Dispatchers.IO) {
                    CoordinatorApi(settings.serverUrl, settings.syncToken, settings.maxNetworkConcurrency)
                        .bootstrapImmich()
                }
                appendLog(
                    "✅ 历史库导入完成：处理 ${b.importedOrUpdated} 项" +
                        "（活跃 ${b.activeCount} / 归档留存 ${b.archivedCount}），可点「扫描预览」查看待拉取清单"
                )
                syncPlan = null
            } catch (t: Throwable) {
                appendLog("❌ 导入历史库失败：${t.message}")
            } finally {
                toolBusy = false
                onKeepScreenOn(false)
            }
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(
                            text = "Immich Mesh Sync",
                            style = MaterialTheme.typography.titleLarge,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "${settings.deviceName} · ${progress.runState.label}",
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    IconButton(onClick = { triggerHealthCheck() }, enabled = !isBusy) {
                        Icon(
                            imageVector = Icons.Rounded.CloudDone,
                            contentDescription = "连接检测",
                            tint = if (healthInfo?.immichReachable == true) {
                                MaterialTheme.colorScheme.primary
                            } else {
                                MaterialTheme.colorScheme.onSurfaceVariant
                            },
                        )
                    }
                },
            )
        },
        bottomBar = {
            NavigationBar {
                AppTab.entries.forEach { tab ->
                    NavigationBarItem(
                        selected = currentTab == tab,
                        onClick = { currentTab = tab },
                        icon = { Icon(tab.icon, contentDescription = tab.label) },
                        label = { Text(tab.label) },
                    )
                }
            }
        },
    ) { innerPadding ->
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
        ) {
            when (currentTab) {
                AppTab.SYNC -> SyncDashboardTab(
                    settings = settings,
                    progress = progress,
                    healthInfo = healthInfo,
                    syncPlan = syncPlan,
                    isSyncActive = isSyncActive,
                    isPausedRequested = isPausedRequested,
                    isBusy = isBusy,
                    recentLogs = logs.takeLast(6),
                    onScanPreview = { triggerScanPreview(jumpToPreview = true) },
                    onQuickSync = { triggerExecuteSync(useExistingPlan = syncPlan, options = syncOptions) },
                    onPause = {
                        runner.controller.pause()
                        appendLog("⏸️ 已请求暂停，等待当前传输块安全收尾...")
                    },
                    onResume = { runner.controller.resume() },
                    onStop = {
                        runner.controller.cancel()
                        activeJob?.cancel()
                    },
                    onHealthCheck = ::triggerHealthCheck,
                    onBootstrap = ::triggerBootstrap,
                    onRequestPermission = ::requestGalleryPermissions,
                    onOpenLogs = { currentTab = AppTab.LOGS },
                    onOpenPreview = { currentTab = AppTab.PREVIEW },
                )

                AppTab.PREVIEW -> PreviewPlanTab(
                    plan = syncPlan,
                    options = syncOptions,
                    defaultAlbumName = settings.defaultUnassignedAlbum,
                    isBusy = isBusy,
                    onOptionsChange = { syncOptions = it },
                    onRescan = { triggerScanPreview(jumpToPreview = false) },
                    onStartSync = { triggerExecuteSync(useExistingPlan = syncPlan, options = syncOptions) },
                )

                AppTab.LOGS -> LogsConsoleTab(
                    logs = logs,
                    failedItems = progress.failedItems,
                    onClear = { logs.clear() },
                )

                AppTab.SETTINGS -> SettingsTab(
                    settings = settings,
                    isBusy = isBusy,
                    onSettingsChange = onSettingsChange,
                )
            }
        }
    }

    pendingDialog?.let { dlg ->
        AlertDialog(
            onDismissRequest = { dlg.deferred.complete(false) },
            icon = { Icon(Icons.Rounded.WarningAmber, contentDescription = null) },
            title = { Text("删除熔断确认") },
            text = {
                Text(
                    "检测到本机有 ${dlg.count} 张已同步照片消失。\n\n" +
                        (dlg.reason ?: "确认将其在 Immich 移入留存相册吗？（原图不会物理删除）")
                )
            },
            confirmButton = {
                Button(onClick = { dlg.deferred.complete(true) }) {
                    Text("确认移入留存区")
                }
            },
            dismissButton = {
                TextButton(onClick = { dlg.deferred.complete(false) }) {
                    Text("取消跳过")
                }
            },
        )
    }
}

@Composable
private fun SyncDashboardTab(
    settings: SyncSettings,
    progress: SyncProgress,
    healthInfo: HealthResponse?,
    syncPlan: SyncPlan?,
    isSyncActive: Boolean,
    isPausedRequested: Boolean,
    isBusy: Boolean,
    recentLogs: List<String>,
    onScanPreview: () -> Unit,
    onQuickSync: () -> Unit,
    onPause: () -> Unit,
    onResume: () -> Unit,
    onStop: () -> Unit,
    onHealthCheck: () -> Unit,
    onBootstrap: () -> Unit,
    onRequestPermission: () -> Unit,
    onOpenLogs: () -> Unit,
    onOpenPreview: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // Hero Status & Live Throughput Card
        ElevatedCard(
            modifier = Modifier.fillMaxWidth(),
            colors = CardDefaults.elevatedCardColors(
                containerColor = when (progress.runState) {
                    SyncRunState.RUNNING, SyncRunState.SCANNING -> MaterialTheme.colorScheme.primaryContainer
                    SyncRunState.PAUSED, SyncRunState.PAUSING -> MaterialTheme.colorScheme.tertiaryContainer
                    SyncRunState.FAILED -> MaterialTheme.colorScheme.errorContainer
                    else -> MaterialTheme.colorScheme.surfaceContainerHigh
                }
            ),
        ) {
            Column(
                modifier = Modifier.padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(
                            imageVector = when (progress.runState) {
                                SyncRunState.COMPLETED -> Icons.Rounded.CheckCircle
                                SyncRunState.FAILED -> Icons.Rounded.ErrorOutline
                                SyncRunState.PAUSED -> Icons.Rounded.Pause
                                else -> Icons.Rounded.CloudSync
                            },
                            contentDescription = null,
                            modifier = Modifier.size(26.dp),
                        )
                        Spacer(Modifier.width(10.dp))
                        Column {
                            Text(
                                text = progress.runState.label,
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.Bold,
                            )
                            Text(
                                text = progress.phase,
                                style = MaterialTheme.typography.bodySmall,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    if (progress.speedBytesPerSec > 1.0) {
                        AssistChip(
                            onClick = {},
                            leadingIcon = { Icon(Icons.Rounded.Speed, null, Modifier.size(16.dp)) },
                            label = { Text(formatSpeed(progress.speedBytesPerSec)) },
                        )
                    }
                }

                if (progress.runState == SyncRunState.SCANNING) {
                    LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                } else if (progress.total > 0 && (isSyncActive || progress.runState == SyncRunState.COMPLETED)) {
                    val frac = (progress.current.toFloat() / progress.total.toFloat()).coerceIn(0f, 1f)
                    LinearProgressIndicator(
                        progress = { frac },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "${progress.current} / ${progress.total} 项（${(frac * 100).roundToInt()}%）",
                            style = MaterialTheme.typography.labelMedium,
                        )
                        Text(
                            text = "已传输 ${formatBytes(progress.bytesTransferred)}",
                            style = MaterialTheme.typography.labelMedium,
                        )
                    }
                }

                // Active concurrency summary & Immich health badge
                Text(
                    text = "并发：SHA-1 ×${settings.hashConcurrency} · 上传 ×${settings.smallUploadConcurrency}/${settings.largeUploadConcurrency} · 下载 ×${settings.downloadConcurrency} · 重试 ${settings.maxRetries}次",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                healthInfo?.let { h ->
                    Text(
                        text = "Immich ${h.immichVersion ?: ""} · 已索引 ${h.trackedAssets} 项 · ${if (h.immichReachable) "在线" else "离线"}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        // Primary Control Buttons (Idle vs Running vs Paused)
        if (!isSyncActive) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                FilledTonalButton(
                    onClick = onScanPreview,
                    enabled = !isBusy,
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(vertical = 14.dp),
                ) {
                    Icon(Icons.Rounded.Preview, contentDescription = null, modifier = Modifier.size(20.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("扫描预览")
                }
                Button(
                    onClick = onQuickSync,
                    enabled = !isBusy,
                    modifier = Modifier.weight(1f),
                    contentPadding = PaddingValues(vertical = 14.dp),
                ) {
                    Icon(Icons.Rounded.PlayArrow, contentDescription = null, modifier = Modifier.size(20.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(if (syncPlan != null) "按预览同步" else "一键同步")
                }
            }
        } else {
            val isPaused = isPausedRequested || progress.runState == SyncRunState.PAUSED || progress.runState == SyncRunState.PAUSING
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (isPaused) {
                    Button(
                        onClick = onResume,
                        modifier = Modifier.weight(1f),
                        contentPadding = PaddingValues(vertical = 14.dp),
                    ) {
                        Icon(Icons.Rounded.PlayArrow, contentDescription = null)
                        Spacer(Modifier.width(8.dp))
                        Text("继续同步")
                    }
                } else {
                    FilledTonalButton(
                        onClick = onPause,
                        modifier = Modifier.weight(1f),
                        contentPadding = PaddingValues(vertical = 14.dp),
                    ) {
                        Icon(Icons.Rounded.Pause, contentDescription = null)
                        Spacer(Modifier.width(8.dp))
                        Text("暂停")
                    }
                }
                OutlinedButton(
                    onClick = onStop,
                    modifier = Modifier.weight(1f),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                    contentPadding = PaddingValues(vertical = 14.dp),
                ) {
                    Icon(Icons.Rounded.Stop, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    Text("安全停止")
                }
            }
        }

        // Current Plan Quick Banner if available
        syncPlan?.let { plan ->
            OutlinedCard(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable(onClick = onOpenPreview),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            "已有同步预览计划（点击查看/勾选）",
                            style = MaterialTheme.typography.titleSmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                        Text(
                            "待传 ${plan.uploadCandidates.size} · 待拉 ${plan.manifest.pullSummary.missingCount}（${formatBytes(plan.manifest.pullSummary.missingTotalBytes)}）· 待留存 ${plan.manifest.deletedCandidates.size}",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    Icon(Icons.Rounded.Preview, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
                }
            }
        }

        // 4 Stat Metric Cards
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            MetricTile("上传", progress.uploadedCount, Modifier.weight(1f))
            MetricTile("秒传", progress.linkedCount, Modifier.weight(1f))
            MetricTile("拉取", progress.pulledCount, Modifier.weight(1f))
            MetricTile("失败", progress.failedItems.size, Modifier.weight(1f), highlightError = progress.failedItems.isNotEmpty())
        }

        // Quick Tools Card
        OutlinedCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("常用操作", style = MaterialTheme.typography.titleSmall)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedButton(
                        onClick = onRequestPermission,
                        enabled = !isBusy,
                        modifier = Modifier.weight(1f),
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 10.dp),
                    ) {
                        Icon(Icons.Rounded.FolderOpen, null, Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("相册权限", maxLines = 1)
                    }
                    OutlinedButton(
                        onClick = onHealthCheck,
                        enabled = !isBusy,
                        modifier = Modifier.weight(1f),
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 10.dp),
                    ) {
                        Icon(Icons.Rounded.CloudDone, null, Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("连接检测", maxLines = 1)
                    }
                }
                FilledTonalButton(
                    onClick = onBootstrap,
                    enabled = !isBusy,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Icon(Icons.Rounded.History, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("导入 Immich 历史图库索引（保留真实文件名与 EXIF）")
                }
            }
        }

        // Compact Recent Logs Preview
        OutlinedCard(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onOpenLogs),
        ) {
            Column(
                modifier = Modifier.padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("最近日志（点击查看全部）", style = MaterialTheme.typography.titleSmall)
                    Icon(Icons.Rounded.Terminal, null, Modifier.size(18.dp))
                }
                if (recentLogs.isEmpty()) {
                    Text(
                        "暂无日志，请先点击「扫描预览」或「连接检测」。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    recentLogs.forEach { line ->
                        Text(
                            text = line,
                            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun MetricTile(
    label: String,
    value: Int,
    modifier: Modifier = Modifier,
    highlightError: Boolean = false,
) {
    Card(
        modifier = modifier,
        colors = CardDefaults.cardColors(
            containerColor = if (highlightError) {
                MaterialTheme.colorScheme.errorContainer
            } else {
                MaterialTheme.colorScheme.surfaceContainerLow
            }
        ),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 10.dp, horizontal = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                text = value.toString(),
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.Bold,
                color = if (highlightError) {
                    MaterialTheme.colorScheme.onErrorContainer
                } else {
                    MaterialTheme.colorScheme.primary
                },
            )
            Text(
                text = label,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun PreviewPlanTab(
    plan: SyncPlan?,
    options: SyncOptions,
    defaultAlbumName: String,
    isBusy: Boolean,
    onOptionsChange: (SyncOptions) -> Unit,
    onRescan: () -> Unit,
    onStartSync: () -> Unit,
) {
    if (plan == null) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(24.dp),
            contentAlignment = Alignment.Center,
        ) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Preview,
                    contentDescription = null,
                    modifier = Modifier.size(56.dp),
                    tint = MaterialTheme.colorScheme.primary,
                )
                Text("尚未生成同步预览", style = MaterialTheme.typography.titleMedium)
                Text(
                    "扫描预览是完全只读操作，不会修改手机相册或 Immich 中的任何照片。你可以先看清待上传、待拉取与待留存的详细列表，再勾选执行。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Button(onClick = onRescan, enabled = !isBusy) {
                    Icon(Icons.Rounded.Refresh, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("立即扫描预览")
                }
            }
        }
        return
    }

    var expandUpload by remember { mutableStateOf(false) }
    var expandPull by remember { mutableStateOf(false) }
    var expandDelete by remember { mutableStateOf(false) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // Summary header
        ElevatedCard(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(14.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text("同步预览计划", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                    Text(
                        "本机扫描 ${plan.localItems.size} 项 · 剩余空间 ${formatBytes(plan.availableStorageBytes)}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Text(
                        "落盘规则：按云端同名相册写入 DCIM/<相册名>（未归类 → DCIM/$defaultAlbumName）",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    if (!plan.manifest.pullSummary.storageSufficient) {
                        Text(
                            "⚠️ 剩余空间不足以拉取全部 ${formatBytes(plan.manifest.pullSummary.missingTotalBytes)}",
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.error,
                        )
                    }
                }
                IconButton(onClick = onRescan, enabled = !isBusy) {
                    Icon(Icons.Rounded.Refresh, contentDescription = "重新扫描")
                }
            }
        }

        // 1. Upload Card (with per-album grouping + expandable file sample)
        PreviewActionCard(
            icon = Icons.Rounded.CloudUpload,
            title = "上传本机新增 / 变更",
            subtitle = "${plan.uploadCandidates.size} 项（约 ${formatBytes(plan.uploadCandidateBytes)}，共 ${plan.uploadAlbums.size} 个本地相册）",
            checked = options.enableUpload,
            onCheckedChange = { onOptionsChange(options.copy(enableUpload = it)) },
            expanded = expandUpload,
            onToggleExpand = { expandUpload = !expandUpload },
            previewLines = plan.uploadCandidates.take(30).map {
                val alb = it.bucketName?.takeIf { b -> b.isNotBlank() }?.let { b -> "[$b] " } ?: ""
                "$alb${it.displayName}  ·  ${formatBytes(it.fileSize)}  ·  ${formatEpochDate(it.takenAtSeconds)}"
            },
            totalCount = plan.uploadCandidates.size,
            extraContent = if (plan.uploadAlbums.isNotEmpty()) {
                {
                    HorizontalDivider(modifier = Modifier.padding(vertical = 6.dp))
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        plan.uploadAlbums.forEach { alb ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 8.dp, vertical = 2.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(
                                    text = "📁 ${alb.albumName ?: "未分类"}",
                                    style = MaterialTheme.typography.bodySmall,
                                    fontWeight = FontWeight.Medium,
                                )
                                Text(
                                    text = "${alb.count} 项 · ${formatBytes(alb.totalBytes)}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                }
            } else null,
        )

        // 2. Pull Card with FULL Per-Album Preview & Per-Album Checkboxes
        val cloudAlbums = plan.manifest.pullSummary.albums
        val allAlbumKeys = cloudAlbums.map { it.albumName }.toSet()
        val effectiveSelected = options.selectedPullAlbums ?: allAlbumKeys
        val selectedAlbumCount = cloudAlbums.count { it.albumName in effectiveSelected }
        val selectedPullItemsCount = if (cloudAlbums.isEmpty()) {
            plan.manifest.pullSummary.missingCount
        } else {
            cloudAlbums.filter { it.albumName in effectiveSelected }.sumOf { it.missingCount }
        }
        val selectedPullBytes = if (cloudAlbums.isEmpty()) {
            plan.manifest.pullSummary.missingTotalBytes
        } else {
            cloudAlbums.filter { it.albumName in effectiveSelected }.sumOf { it.missingBytes }
        }

        PreviewActionCard(
            icon = Icons.Rounded.CloudDownload,
            title = "从 Immich 按云端同名相册升序拉取",
            subtitle = if (cloudAlbums.isNotEmpty()) {
                "已选 $selectedAlbumCount / ${cloudAlbums.size} 个云端相册 · 共 $selectedPullItemsCount 项（约 ${formatBytes(selectedPullBytes)}）"
            } else {
                "${plan.manifest.pullSummary.missingCount} 项（约 ${formatBytes(plan.manifest.pullSummary.missingTotalBytes)}）"
            },
            checked = options.enablePull,
            onCheckedChange = { onOptionsChange(options.copy(enablePull = it)) },
            expanded = expandPull,
            onToggleExpand = { expandPull = !expandPull },
            previewLines = plan.pullPreviewItems.map {
                val targetAlb = it.albumName?.takeIf { a -> a.isNotBlank() } ?: defaultAlbumName
                val exifTag = if (it.exifStatus == "MISSING_EXIF") " [无EXIF]" else ""
                "[$targetAlb] ${it.originalFilename}$exifTag  ·  ${formatBytes(it.fileSize)}  ·  ${formatEpochDate(it.canonicalTakenAt)}"
            },
            totalCount = plan.manifest.pullSummary.missingCount.toInt(),
            extraContent = if (cloudAlbums.isNotEmpty()) {
                {
                    HorizontalDivider(modifier = Modifier.padding(vertical = 8.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "全部云端相册明细（共 ${cloudAlbums.size} 个）",
                            style = MaterialTheme.typography.labelLarge,
                            color = MaterialTheme.colorScheme.primary,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                            TextButton(
                                onClick = {
                                    onOptionsChange(
                                        options.copy(
                                            enablePull = true,
                                            selectedPullAlbums = allAlbumKeys,
                                        )
                                    )
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            ) {
                                Text("全选", style = MaterialTheme.typography.labelMedium)
                            }
                            TextButton(
                                onClick = {
                                    onOptionsChange(
                                        options.copy(selectedPullAlbums = emptySet())
                                    )
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            ) {
                                Text("全不选", style = MaterialTheme.typography.labelMedium)
                            }
                        }
                    }

                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        cloudAlbums.forEach { alb ->
                            val isChecked = alb.albumName in effectiveSelected
                            val displayName = alb.albumName?.takeIf { it.isNotBlank() }
                                ?: "未归类 → $defaultAlbumName"
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        val next = effectiveSelected.toMutableSet()
                                        if (isChecked) next.remove(alb.albumName) else next.add(alb.albumName)
                                        onOptionsChange(
                                            options.copy(
                                                enablePull = next.isNotEmpty() || options.enablePull,
                                                selectedPullAlbums = next,
                                            )
                                        )
                                    }
                                    .padding(vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Checkbox(
                                    checked = isChecked,
                                    onCheckedChange = { checked ->
                                        val next = effectiveSelected.toMutableSet()
                                        if (checked) next.add(alb.albumName) else next.remove(alb.albumName)
                                        onOptionsChange(
                                            options.copy(
                                                enablePull = next.isNotEmpty() || options.enablePull,
                                                selectedPullAlbums = next,
                                            )
                                        )
                                    },
                                )
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = displayName,
                                        style = MaterialTheme.typography.bodyMedium,
                                        fontWeight = FontWeight.Medium,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    Text(
                                        text = "目标目录：DCIM/${alb.albumName?.takeIf { it.isNotBlank() } ?: defaultAlbumName}",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                Spacer(Modifier.width(8.dp))
                                Column(horizontalAlignment = Alignment.End) {
                                    Text(
                                        text = "${alb.missingCount} 项",
                                        style = MaterialTheme.typography.labelLarge,
                                        color = MaterialTheme.colorScheme.primary,
                                    )
                                    Text(
                                        text = formatBytes(alb.missingBytes),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            } else null,
        )

        // 3. Archive Local Deletions Card
        PreviewActionCard(
            icon = Icons.Rounded.DeleteOutline,
            title = "本地已删移入 Immich 留存相册",
            subtitle = if (plan.manifest.requiresDeleteConfirm) {
                "${plan.manifest.deletedCandidates.size} 项（⚠️ 触发熔断阈值，原图不会物理删除）"
            } else {
                "${plan.manifest.deletedCandidates.size} 项（归档到留存相册，原图不删除）"
            },
            checked = options.enableArchiveDeletes,
            onCheckedChange = { onOptionsChange(options.copy(enableArchiveDeletes = it)) },
            expanded = expandDelete,
            onToggleExpand = { expandDelete = !expandDelete },
            previewLines = plan.manifest.deletedCandidates.take(30).map {
                "${it.originalFilename}  ·  ${formatEpochDate(it.canonicalTakenAt)}"
            },
            totalCount = plan.manifest.deletedCandidates.size,
            isWarning = plan.manifest.requiresDeleteConfirm,
        )

        if (plan.manifest.pendingLocalCleanup.isNotEmpty()) {
            OutlinedCard(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(14.dp)) {
                    Text(
                        "ℹ️ 其他设备已移入留存区：${plan.manifest.pendingLocalCleanup.size} 项",
                        style = MaterialTheme.typography.titleSmall,
                    )
                    Text(
                        "为保护数据安全，客户端不会静默删除你的本机原图，仅作提示。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        val anythingSelected = options.enableUpload || options.enablePull || options.enableArchiveDeletes
        Button(
            onClick = onStartSync,
            enabled = !isBusy && anythingSelected,
            modifier = Modifier.fillMaxWidth(),
            contentPadding = PaddingValues(vertical = 14.dp),
        ) {
            Icon(Icons.Rounded.PlayArrow, null)
            Spacer(Modifier.width(8.dp))
            Text("按已勾选项开始同步")
        }
    }
}

@Composable
private fun PreviewActionCard(
    icon: ImageVector,
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    expanded: Boolean,
    onToggleExpand: () -> Unit,
    previewLines: List<String>,
    totalCount: Int,
    isWarning: Boolean = false,
    extraContent: (@Composable () -> Unit)? = null,
) {
    OutlinedCard(
        modifier = Modifier.fillMaxWidth(),
        colors = if (isWarning) {
            CardDefaults.outlinedCardColors(containerColor = MaterialTheme.colorScheme.errorContainer.copy(alpha = 0.35f))
        } else {
            CardDefaults.outlinedCardColors()
        },
    ) {
        Column(modifier = Modifier.padding(12.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Checkbox(checked = checked, onCheckedChange = onCheckedChange)
                Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
                Spacer(Modifier.width(10.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(title, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Medium)
                    Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (previewLines.isNotEmpty()) {
                    IconButton(onClick = onToggleExpand) {
                        Icon(
                            imageVector = if (expanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                            contentDescription = "展开样本明细",
                        )
                    }
                }
            }

            extraContent?.invoke()

            if (expanded && previewLines.isNotEmpty()) {
                HorizontalDivider(modifier = Modifier.padding(vertical = 6.dp))
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    previewLines.forEach { line ->
                        Text(
                            text = "• $line",
                            style = MaterialTheme.typography.bodySmall,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    if (totalCount > previewLines.size) {
                        Text(
                            text = "... 仅展示前 ${previewLines.size} 条文件样本，共 $totalCount 项",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun LogsConsoleTab(
    logs: List<String>,
    failedItems: List<FailedSyncItem>,
    onClear: () -> Unit,
) {
    val context = LocalContext.current

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("运行日志（${logs.size} 行）", style = MaterialTheme.typography.titleMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    onClick = {
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        cm.setPrimaryClip(ClipData.newPlainText("immich-mesh-sync-logs", logs.joinToString("\n")))
                        Toast.makeText(context, "日志已复制", Toast.LENGTH_SHORT).show()
                    },
                    enabled = logs.isNotEmpty(),
                ) {
                    Icon(Icons.Rounded.ContentCopy, null, Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("复制")
                }
                OutlinedButton(onClick = onClear, enabled = logs.isNotEmpty()) {
                    Icon(Icons.Rounded.DeleteSweep, null, Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("清空")
                }
            }
        }

        if (failedItems.isNotEmpty()) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.errorContainer),
            ) {
                Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(
                        "⚠️ 本次失败并已跳过 ${failedItems.size} 项（已防损坏，下次同步自动补齐）",
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.onErrorContainer,
                    )
                    failedItems.take(10).forEach { f ->
                        Text(
                            "[${f.direction}] ${f.filename}: ${f.error}",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onErrorContainer,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }

        OutlinedCard(modifier = Modifier.weight(1f).fillMaxWidth()) {
            if (logs.isEmpty()) {
                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Text("暂无日志", color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            } else {
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    items(logs) { line ->
                        Text(
                            text = line,
                            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SettingsTab(
    settings: SyncSettings,
    isBusy: Boolean,
    onSettingsChange: (SyncSettings) -> Unit,
) {
    var showToken by remember { mutableStateOf(false) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        // 1. Server Connection Card
        OutlinedCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("服务器与设备", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                OutlinedTextField(
                    value = settings.serverUrl,
                    onValueChange = { onSettingsChange(settings.copy(serverUrl = it)) },
                    label = { Text("Coordinator 地址") },
                    placeholder = { Text("http://192.168.1.100:8090") },
                    singleLine = true,
                    enabled = !isBusy,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = settings.syncToken,
                    onValueChange = { onSettingsChange(settings.copy(syncToken = it)) },
                    label = { Text("SYNC_TOKEN") },
                    singleLine = true,
                    enabled = !isBusy,
                    visualTransformation = if (showToken) VisualTransformation.None else PasswordVisualTransformation(),
                    trailingIcon = {
                        IconButton(onClick = { showToken = !showToken }) {
                            Icon(
                                imageVector = if (showToken) Icons.Rounded.VisibilityOff else Icons.Rounded.Visibility,
                                contentDescription = "显示/隐藏 Token",
                            )
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = settings.deviceName,
                    onValueChange = { onSettingsChange(settings.copy(deviceName = it)) },
                    label = { Text("设备名称") },
                    singleLine = true,
                    enabled = !isBusy,
                    modifier = Modifier.fillMaxWidth(),
                )
                Text(
                    text = "设备 ID：${settings.deviceId}（自动生成，不可更改）",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }

        // 2. Multi-Threading & Performance Card
        OutlinedCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Rounded.Speed, null, tint = MaterialTheme.colorScheme.primary)
                    Spacer(Modifier.width(8.dp))
                    Text("多线程与性能（推荐 7+ 芯片保持默认或调高）", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                }

                IntSliderSetting(
                    label = "SHA-1 哈希并发线程",
                    value = settings.hashConcurrency,
                    range = 2..12,
                    unit = "线程",
                    enabled = !isBusy,
                    onChange = { onSettingsChange(settings.copy(hashConcurrency = it)) },
                )
                IntSliderSetting(
                    label = "小文件上传并发数",
                    value = settings.smallUploadConcurrency,
                    range = 2..16,
                    unit = "并发",
                    enabled = !isBusy,
                    onChange = { onSettingsChange(settings.copy(smallUploadConcurrency = it)) },
                )
                IntSliderSetting(
                    label = "大视频上传并发数",
                    value = settings.largeUploadConcurrency,
                    range = 1..4,
                    unit = "并发",
                    enabled = !isBusy,
                    onChange = { onSettingsChange(settings.copy(largeUploadConcurrency = it)) },
                )
                IntSliderSetting(
                    label = "流水线下载并发数",
                    value = settings.downloadConcurrency,
                    range = 2..16,
                    unit = "并发",
                    enabled = !isBusy,
                    onChange = { onSettingsChange(settings.copy(downloadConcurrency = it)) },
                )
                IntSliderSetting(
                    label = "单文件网络失败自动重试",
                    value = settings.maxRetries,
                    range = 0..5,
                    unit = "次",
                    enabled = !isBusy,
                    onChange = { onSettingsChange(settings.copy(maxRetries = it)) },
                )

                Text("大文件分流阈值", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(20, 50, 100).forEach { mb ->
                        FilterChip(
                            selected = settings.largeFileThresholdMb == mb,
                            onClick = { onSettingsChange(settings.copy(largeFileThresholdMb = mb)) },
                            enabled = !isBusy,
                            label = { Text("$mb MB") },
                        )
                    }
                }

                Text("每批拉取数量", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(50, 100, 200).forEach { sz ->
                        FilterChip(
                            selected = settings.pullBatchSize == sz,
                            onClick = { onSettingsChange(settings.copy(pullBatchSize = sz)) },
                            enabled = !isBusy,
                            label = { Text("$sz 项/批") },
                        )
                    }
                }
            }
        }

        // 3. Protection & EXIF Card
        OutlinedCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Rounded.Security, null, tint = MaterialTheme.colorScheme.primary)
                    Spacer(Modifier.width(8.dp))
                    Text("相册映射与防损坏保护", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                }

                OutlinedTextField(
                    value = settings.defaultUnassignedAlbum,
                    onValueChange = { onSettingsChange(settings.copy(defaultUnassignedAlbum = it)) },
                    label = { Text("未归类云端照片默认相册名") },
                    supportingText = { Text("已归属云端相册的照片/视频统一写入 DCIM/<云端相册名>，未归属任何相册的放入 DCIM/<此名称>") },
                    singleLine = true,
                    enabled = !isBusy,
                    modifier = Modifier.fillMaxWidth(),
                )
                SwitchSettingRow(
                    title = "上传时同步本地相册名到 Immich",
                    subtitle = "新拍/本地相册照片上传后自动归入 Immich 同名相册",
                    checked = settings.syncAlbumsOnUpload,
                    enabled = !isBusy,
                    onCheckedChange = { onSettingsChange(settings.copy(syncAlbumsOnUpload = it)) },
                )
                SwitchSettingRow(
                    title = "无 EXIF 的 JPG 无损补写拍摄时间头",
                    subtitle = "解决微信/截图拉回系统相册后日期错乱，配合双哈希防循环",
                    checked = settings.patchExifForNonExifJpeg,
                    enabled = !isBusy,
                    onCheckedChange = { onSettingsChange(settings.copy(patchExifForNonExifJpeg = it)) },
                )
                SwitchSettingRow(
                    title = "同步期间保持屏幕常亮",
                    subtitle = "防止锁屏后被系统杀后台导致中断",
                    checked = settings.keepScreenOn,
                    enabled = !isBusy,
                    onCheckedChange = { onSettingsChange(settings.copy(keepScreenOn = it)) },
                )
                Text(
                    text = "已强制开启：下载 SHA-1 / Content-Length 完整性校验 + MediaStore IS_PENDING 原子落盘 + 每 10 项自动断点确认。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }

        // 4. Material You Appearance Card
        OutlinedCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("外观（Material You）", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    SwitchSettingRow(
                        title = "动态壁纸取色（Monet）",
                        subtitle = "跟随手机当前壁纸自动生成主题色板",
                        checked = settings.dynamicColor,
                        enabled = true,
                        onCheckedChange = { onSettingsChange(settings.copy(dynamicColor = it)) },
                    )
                }
                Text("深浅色模式", style = MaterialTheme.typography.labelLarge)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    ThemeMode.entries.forEach { mode ->
                        FilterChip(
                            selected = settings.themeMode == mode,
                            onClick = { onSettingsChange(settings.copy(themeMode = mode)) },
                            label = { Text(mode.label) },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun IntSliderSetting(
    label: String,
    value: Int,
    range: IntRange,
    unit: String,
    enabled: Boolean,
    onChange: (Int) -> Unit,
) {
    Column {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(label, style = MaterialTheme.typography.bodyMedium)
            Text(
                "$value $unit",
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.primary,
                fontWeight = FontWeight.SemiBold,
            )
        }
        Slider(
            value = value.toFloat(),
            onValueChange = { onChange(it.roundToInt().coerceIn(range.first, range.last)) },
            valueRange = range.first.toFloat()..range.last.toFloat(),
            steps = (range.last - range.first - 1).coerceAtLeast(0),
            enabled = enabled,
        )
    }
}

@Composable
private fun SwitchSettingRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f).padding(end = 12.dp)) {
            Text(title, style = MaterialTheme.typography.bodyMedium)
            Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Switch(checked = checked, onCheckedChange = onCheckedChange, enabled = enabled)
    }
}
