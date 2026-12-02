package com.immichmeshsync.android

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.CloudUpload
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.PlayCircleFilled
import androidx.compose.material.icons.rounded.Preview
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

private sealed class OpenedAlbum {
    data class Cloud(val album: PullAlbumSummaryDto) : OpenedAlbum()
    data class Local(val album: LocalAlbumSummary) : OpenedAlbum()
    data object Deleted : OpenedAlbum()
    data object PendingCleanup : OpenedAlbum()
}

private sealed class LightboxTarget {
    data class Remote(val item: PullAssetItemDto, val targetDir: String) : LightboxTarget()
    data class Local(val item: LocalMediaItem) : LightboxTarget()
    data class Deleted(val item: DeletedCandidateDto) : LightboxTarget()
    data class PendingCleanup(val item: PendingLocalCleanupDto, val local: LocalMediaItem?) : LightboxTarget()
}

@Composable
fun VisualPreviewTab(
    plan: SyncPlan?,
    settings: SyncSettings,
    options: SyncOptions,
    isBusy: Boolean,
    onOptionsChange: (SyncOptions) -> Unit,
    onRescan: () -> Unit,
    onStartSync: () -> Unit,
    onCleanPendingLocal: (List<String>) -> Unit = {},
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
                    "扫描预览是完全只读操作，不会修改手机相册或 Immich 中的任何照片。扫描后可直观浏览每个云端相册的封面与照片缩略图网格，再按相册勾选执行。",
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

    val context = LocalContext.current
    val previewApi = remember(settings.serverUrl, settings.syncToken) {
        CoordinatorApi(
            baseUrl = settings.serverUrl,
            token = settings.syncToken,
            maxConcurrency = 12,
        )
    }
    val thumbLoader = remember(context, previewApi) {
        ThumbnailLoader(context.applicationContext, previewApi)
    }

    var openedAlbum by remember(plan.scannedAtMillis) { mutableStateOf<OpenedAlbum?>(null) }
    var lightbox by remember { mutableStateOf<LightboxTarget?>(null) }

    val cloudAlbums = plan.manifest.pullSummary.albums
    val allAlbumKeys = remember(cloudAlbums) { cloudAlbums.map { it.albumName }.toSet() }
    val effectiveSelected = options.selectedPullAlbums ?: allAlbumKeys

    val uploadAlbums = plan.uploadAlbums
    val allUploadKeys = remember(uploadAlbums) { uploadAlbums.map { it.albumName }.toSet() }
    val effectiveSelectedUploads = options.selectedUploadAlbums ?: allUploadKeys

    BackHandler(enabled = openedAlbum != null) {
        openedAlbum = null
    }

    when (val opened = openedAlbum) {
        is OpenedAlbum.Cloud -> {
            CloudAlbumDetailScreen(
                album = opened.album,
                deviceId = settings.deviceId,
                defaultAlbumName = settings.defaultUnassignedAlbum,
                api = previewApi,
                thumbLoader = thumbLoader,
                isChecked = options.enablePull && (opened.album.albumName in effectiveSelected),
                onToggleChecked = { checked ->
                    val next = if (!options.enablePull && checked) {
                        setOf(opened.album.albumName)
                    } else {
                        effectiveSelected.toMutableSet().apply {
                            if (checked) add(opened.album.albumName) else remove(opened.album.albumName)
                        }
                    }
                    onOptionsChange(
                        options.copy(
                            enablePull = next.isNotEmpty() || options.enablePull,
                            selectedPullAlbums = next,
                        )
                    )
                },
                onBack = { openedAlbum = null },
                onItemClick = { item, dir -> lightbox = LightboxTarget.Remote(item, dir) },
            )
        }

        is OpenedAlbum.Local -> {
            LocalAlbumDetailScreen(
                album = opened.album,
                thumbLoader = thumbLoader,
                isChecked = options.enableUpload && (opened.album.albumName in effectiveSelectedUploads),
                onToggleChecked = { checked ->
                    val next = if (!options.enableUpload && checked) {
                        setOf(opened.album.albumName)
                    } else {
                        effectiveSelectedUploads.toMutableSet().apply {
                            if (checked) add(opened.album.albumName) else remove(opened.album.albumName)
                        }
                    }
                    onOptionsChange(
                        options.copy(
                            enableUpload = next.isNotEmpty() || options.enableUpload,
                            selectedUploadAlbums = next,
                        )
                    )
                },
                onBack = { openedAlbum = null },
                onItemClick = { item -> lightbox = LightboxTarget.Local(item) },
            )
        }

        OpenedAlbum.Deleted -> {
            DeletedCandidatesDetailScreen(
                candidates = plan.manifest.deletedCandidates,
                requiresConfirm = plan.manifest.requiresDeleteConfirm,
                confirmReason = plan.manifest.deleteConfirmReason,
                thumbLoader = thumbLoader,
                isChecked = options.enableArchiveDeletes,
                onToggleChecked = { checked ->
                    onOptionsChange(options.copy(enableArchiveDeletes = checked))
                },
                onBack = { openedAlbum = null },
                onItemClick = { item -> lightbox = LightboxTarget.Deleted(item) },
            )
        }

        OpenedAlbum.PendingCleanup -> {
            PendingCleanupDetailScreen(
                items = plan.manifest.pendingLocalCleanup,
                localById = plan.localById,
                thumbLoader = thumbLoader,
                isBusy = isBusy,
                onBack = { openedAlbum = null },
                onItemClick = { item ->
                    lightbox = LightboxTarget.PendingCleanup(item, plan.localById[item.localId])
                },
                onCleanSelected = { ids ->
                    onCleanPendingLocal(ids)
                },
            )
        }

        null -> {
            AlbumOverviewScreen(
                plan = plan,
                defaultAlbumName = settings.defaultUnassignedAlbum,
                options = options,
                effectiveSelected = effectiveSelected,
                allAlbumKeys = allAlbumKeys,
                effectiveSelectedUploads = effectiveSelectedUploads,
                allUploadKeys = allUploadKeys,
                isBusy = isBusy,
                thumbLoader = thumbLoader,
                onOptionsChange = onOptionsChange,
                onRescan = onRescan,
                onStartSync = onStartSync,
                onOpenCloudAlbum = { openedAlbum = OpenedAlbum.Cloud(it) },
                onOpenLocalAlbum = { openedAlbum = OpenedAlbum.Local(it) },
                onOpenDeletedCandidates = { openedAlbum = OpenedAlbum.Deleted },
                onOpenPendingCleanup = { openedAlbum = OpenedAlbum.PendingCleanup },
                onCleanPendingLocal = onCleanPendingLocal,
            )
        }
    }

    lightbox?.let { target ->
        AssetLightboxDialog(
            target = target,
            thumbLoader = thumbLoader,
            onDismiss = { lightbox = null },
        )
    }
}

@Composable
private fun AlbumOverviewScreen(
    plan: SyncPlan,
    defaultAlbumName: String,
    options: SyncOptions,
    effectiveSelected: Set<String?>,
    allAlbumKeys: Set<String?>,
    effectiveSelectedUploads: Set<String?>,
    allUploadKeys: Set<String?>,
    isBusy: Boolean,
    thumbLoader: ThumbnailLoader,
    onOptionsChange: (SyncOptions) -> Unit,
    onRescan: () -> Unit,
    onStartSync: () -> Unit,
    onOpenCloudAlbum: (PullAlbumSummaryDto) -> Unit,
    onOpenLocalAlbum: (LocalAlbumSummary) -> Unit,
    onOpenDeletedCandidates: () -> Unit,
    onOpenPendingCleanup: () -> Unit,
    onCleanPendingLocal: (List<String>) -> Unit,
) {
    val cloudAlbums = plan.manifest.pullSummary.albums
    val deletedCandidates = plan.manifest.deletedCandidates
    val selectedUploadAlbumCount = plan.uploadAlbums.count { it.albumName in effectiveSelectedUploads }
    val selectedUploadCount = plan.uploadAlbums
        .filter { it.albumName in effectiveSelectedUploads }
        .sumOf { it.count }
    val selectedUploadBytes = plan.uploadAlbums
        .filter { it.albumName in effectiveSelectedUploads }
        .sumOf { it.totalBytes }
    val selectedAlbumCount = cloudAlbums.count { it.albumName in effectiveSelected }
    val selectedPullCount = if (cloudAlbums.isEmpty()) {
        plan.manifest.pullSummary.missingCount
    } else {
        cloudAlbums.filter { it.albumName in effectiveSelected }.sumOf { it.missingCount }
    }
    val selectedPullBytes = if (cloudAlbums.isEmpty()) {
        plan.manifest.pullSummary.missingTotalBytes
    } else {
        cloudAlbums.filter { it.albumName in effectiveSelected }.sumOf { it.missingBytes }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        LazyVerticalGrid(
            columns = GridCells.Fixed(2),
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // 1. Compact Header + Phase Toggle Chips
            item(span = { GridItemSpan(maxLineSpan) }) {
                ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    "相册同步预览",
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Text(
                                    "本机 ${plan.localItems.size} 项 · 剩余空间 ${formatBytes(plan.availableStorageBytes)}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                Text(
                                    "点击任意相册卡片即可浏览照片缩略图网格",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.primary,
                                )
                            }
                            IconButton(onClick = onRescan, enabled = !isBusy) {
                                Icon(Icons.Rounded.Refresh, contentDescription = "重新扫描")
                            }
                        }

                        if (plan.availableStorageBytes < selectedPullBytes && options.enablePull) {
                            Text(
                                "⚠️ 剩余空间不足以拉取已选 ${formatBytes(selectedPullBytes)}",
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.error,
                            )
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            FilterChip(
                                selected = options.enableUpload,
                                onClick = { onOptionsChange(options.copy(enableUpload = !options.enableUpload)) },
                                label = {
                                    Text(
                                        "上传 $selectedUploadCount",
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                },
                                leadingIcon = {
                                    Icon(
                                        if (options.enableUpload) Icons.Rounded.Check else Icons.Rounded.CloudUpload,
                                        null,
                                        Modifier.size(16.dp),
                                    )
                                },
                            )
                            FilterChip(
                                selected = options.enablePull,
                                onClick = { onOptionsChange(options.copy(enablePull = !options.enablePull)) },
                                label = {
                                    Text(
                                        "拉取 $selectedPullCount",
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                },
                                leadingIcon = {
                                    Icon(
                                        if (options.enablePull) Icons.Rounded.Check else Icons.Rounded.CloudDownload,
                                        null,
                                        Modifier.size(16.dp),
                                    )
                                },
                            )
                            if (deletedCandidates.isNotEmpty()) {
                                FilterChip(
                                    selected = options.enableArchiveDeletes,
                                    onClick = {
                                        onOptionsChange(
                                            options.copy(enableArchiveDeletes = !options.enableArchiveDeletes)
                                        )
                                    },
                                    label = { Text("留存 ${deletedCandidates.size}") },
                                    leadingIcon = {
                                        Icon(Icons.Rounded.DeleteOutline, null, Modifier.size(16.dp))
                                    },
                                )
                            }
                        }
                    }
                }
            }

            // 1.5 Local Deleted Candidates Visual Card (parity with HarmonyOS PreviewTab)
            if (deletedCandidates.isNotEmpty()) {
                item(span = { GridItemSpan(maxLineSpan) }) {
                    DeletedCandidatesOverviewCard(
                        candidates = deletedCandidates,
                        requiresConfirm = plan.manifest.requiresDeleteConfirm,
                        confirmReason = plan.manifest.deleteConfirmReason,
                        thumbLoader = thumbLoader,
                        enabled = options.enableArchiveDeletes,
                        onToggleEnabled = { checked ->
                            onOptionsChange(options.copy(enableArchiveDeletes = checked))
                        },
                        onClick = onOpenDeletedCandidates,
                    )
                }
            }

            // 1.6 Cross-device deleted -> Pending Local Cleanup Visual Card (explicit opt-in action)
            val pendingCleanup = plan.manifest.pendingLocalCleanup
            if (pendingCleanup.isNotEmpty()) {
                item(span = { GridItemSpan(maxLineSpan) }) {
                    PendingCleanupOverviewCard(
                        items = pendingCleanup,
                        localById = plan.localById,
                        thumbLoader = thumbLoader,
                        isBusy = isBusy,
                        onOpenDetail = onOpenPendingCleanup,
                        onCleanAll = { onCleanPendingLocal(pendingCleanup.map { it.localId }) },
                    )
                }
            }

            // 2. Local Upload Albums Section
            if (plan.uploadAlbums.isNotEmpty()) {
                item(span = { GridItemSpan(maxLineSpan) }) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 4.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "本机待上传相册（已选 $selectedUploadAlbumCount / ${plan.uploadAlbums.size} 个）",
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            Text(
                                text = "共 $selectedUploadCount 项 · ${formatBytes(selectedUploadBytes)} · 含去 EXIF 图像流自动去重",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                            TextButton(
                                onClick = {
                                    onOptionsChange(
                                        options.copy(
                                            enableUpload = true,
                                            selectedUploadAlbums = allUploadKeys,
                                        )
                                    )
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            ) {
                                Text("全选", style = MaterialTheme.typography.labelMedium)
                            }
                            TextButton(
                                onClick = {
                                    onOptionsChange(options.copy(selectedUploadAlbums = emptySet()))
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            ) {
                                Text("全不选", style = MaterialTheme.typography.labelMedium)
                            }
                        }
                    }
                }

                items(plan.uploadAlbums, key = { "local:${it.albumName ?: "__null__"}" }) { alb ->
                    val isChecked = options.enableUpload && (alb.albumName in effectiveSelectedUploads)
                    LocalAlbumCoverCard(
                        album = alb,
                        thumbLoader = thumbLoader,
                        isChecked = isChecked,
                        onToggleChecked = { checked ->
                            val next = if (!options.enableUpload && checked) {
                                setOf(alb.albumName)
                            } else {
                                effectiveSelectedUploads.toMutableSet().apply {
                                    if (checked) add(alb.albumName) else remove(alb.albumName)
                                }
                            }
                            onOptionsChange(
                                options.copy(
                                    enableUpload = next.isNotEmpty() || options.enableUpload,
                                    selectedUploadAlbums = next,
                                )
                            )
                        },
                        onClick = { onOpenLocalAlbum(alb) },
                    )
                }
            }

            // 3. Cloud Pull Albums Section
            item(span = { GridItemSpan(maxLineSpan) }) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "云端相册（已选 $selectedAlbumCount / ${cloudAlbums.size} 个）",
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = MaterialTheme.colorScheme.primary,
                        )
                        Text(
                            text = "共 $selectedPullCount 项 · ${formatBytes(selectedPullBytes)} · 非相机落盘 Pictures/<相册名>",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (cloudAlbums.isNotEmpty()) {
                        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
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
                                    onOptionsChange(options.copy(selectedPullAlbums = emptySet()))
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            ) {
                                Text("全不选", style = MaterialTheme.typography.labelMedium)
                            }
                        }
                    }
                }
            }

            if (cloudAlbums.isEmpty()) {
                item(span = { GridItemSpan(maxLineSpan) }) {
                    OutlinedCard(modifier = Modifier.fillMaxWidth()) {
                        Text(
                            text = if (plan.manifest.pullSummary.missingCount == 0L) {
                                "✅ 所有云端相册均已同步到本机，暂无待拉取项。"
                            } else {
                                "待拉取 ${plan.manifest.pullSummary.missingCount} 项（约 ${formatBytes(plan.manifest.pullSummary.missingTotalBytes)}），请更新服务端镜像以启用按相册封面预览。"
                            },
                            modifier = Modifier.padding(16.dp),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            } else {
                items(cloudAlbums, key = { "cloud:${it.albumName ?: "__unassigned__"}" }) { alb ->
                    val isChecked = options.enablePull && (alb.albumName in effectiveSelected)
                    CloudAlbumCoverCard(
                        album = alb,
                        defaultAlbumName = defaultAlbumName,
                        thumbLoader = thumbLoader,
                        isChecked = isChecked,
                        onToggleChecked = { checked ->
                            val next = if (!options.enablePull && checked) {
                                setOf(alb.albumName)
                            } else {
                                effectiveSelected.toMutableSet().apply {
                                    if (checked) add(alb.albumName) else remove(alb.albumName)
                                }
                            }
                            onOptionsChange(
                                options.copy(
                                    enablePull = next.isNotEmpty() || options.enablePull,
                                    selectedPullAlbums = next,
                                )
                            )
                        },
                        onClick = { onOpenCloudAlbum(alb) },
                    )
                }
            }
        }

        // Fixed Bottom Start Sync Bar
        Surface(
            tonalElevation = 3.dp,
            shadowElevation = 6.dp,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 10.dp),
            ) {
                val canStart = !isBusy && (
                    (options.enableUpload && (plan.uploadAlbums.isEmpty() || selectedUploadAlbumCount > 0)) ||
                        (options.enablePull && (cloudAlbums.isEmpty() || selectedAlbumCount > 0)) ||
                        options.enableArchiveDeletes
                    )
                Button(
                    onClick = onStartSync,
                    enabled = canStart,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp),
                ) {
                    Icon(Icons.Rounded.PlayArrow, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    val parts = mutableListOf<String>()
                    if (options.enableUpload && selectedUploadCount > 0) {
                        parts.add("上传 $selectedUploadCount")
                    }
                    if (options.enablePull && selectedPullCount > 0) {
                        parts.add("拉取 $selectedPullCount · ${formatBytes(selectedPullBytes)}")
                    }
                    if (options.enableArchiveDeletes && deletedCandidates.isNotEmpty()) {
                        parts.add("留存 ${deletedCandidates.size}")
                    }
                    val summaryLabel = if (parts.isEmpty()) {
                        "按已勾选项开始同步"
                    } else {
                        "开始同步（${parts.joinToString(" / ")}）"
                    }
                    Text(
                        text = summaryLabel,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun CloudAlbumCoverCard(
    album: PullAlbumSummaryDto,
    defaultAlbumName: String,
    thumbLoader: ThumbnailLoader,
    isChecked: Boolean,
    onToggleChecked: (Boolean) -> Unit,
    onClick: () -> Unit,
) {
    val displayName = album.albumName?.takeIf { it.isNotBlank() } ?: "未归类 → $defaultAlbumName"
    val targetDir = formatTargetAlbumDir(album.albumName, defaultAlbumName)

    OutlinedCard(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
    ) {
        Column {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(1.15f),
            ) {
                RemoteThumbnailImage(
                    loader = thumbLoader,
                    assetId = album.coverAssetId,
                    contentDescription = displayName,
                    size = "thumbnail",
                    modifier = Modifier.fillMaxSize(),
                )

                // Subtle bottom scrim for count pill readability
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(44.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color.Black.copy(alpha = 0.62f))
                            )
                        ),
                )

                // Top-right selection checkbox pill
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(6.dp)
                        .size(32.dp)
                        .clip(CircleShape)
                        .background(Color.Black.copy(alpha = 0.45f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Checkbox(
                        checked = isChecked,
                        onCheckedChange = onToggleChecked,
                        colors = CheckboxDefaults.colors(
                            checkedColor = MaterialTheme.colorScheme.primary,
                            uncheckedColor = Color.White,
                            checkmarkColor = MaterialTheme.colorScheme.onPrimary,
                        ),
                    )
                }

                // Bottom-right count & size badge
                Text(
                    text = "${album.missingCount} 项 · ${formatBytes(album.missingBytes)}",
                    style = MaterialTheme.typography.labelSmall,
                    color = Color.White,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .padding(horizontal = 8.dp, vertical = 6.dp),
                )
            }

            Column(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = displayName,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = targetDir,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun LocalAlbumCoverCard(
    album: LocalAlbumSummary,
    thumbLoader: ThumbnailLoader,
    isChecked: Boolean,
    onToggleChecked: (Boolean) -> Unit,
    onClick: () -> Unit,
) {
    val displayName = album.albumName?.takeIf { it.isNotBlank() } ?: "未分类"

    OutlinedCard(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
    ) {
        Column {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(1.25f),
            ) {
                LocalThumbnailImage(
                    loader = thumbLoader,
                    uri = album.coverUri,
                    contentDescription = displayName,
                    modifier = Modifier.fillMaxSize(),
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(40.dp)
                        .align(Alignment.BottomCenter)
                        .background(
                            Brush.verticalGradient(
                                listOf(Color.Transparent, Color.Black.copy(alpha = 0.62f))
                            )
                        ),
                )
                Text(
                    text = "${album.count} 项 · ${formatBytes(album.totalBytes)}",
                    style = MaterialTheme.typography.labelSmall,
                    color = Color.White,
                    fontWeight = FontWeight.Medium,
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .padding(horizontal = 8.dp, vertical = 6.dp),
                )
                Box(
                    modifier = Modifier
                        .align(Alignment.TopStart)
                        .padding(6.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(
                            if (isChecked) MaterialTheme.colorScheme.primary.copy(alpha = 0.85f)
                            else Color.Black.copy(alpha = 0.55f)
                        )
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                ) {
                    Text(
                        text = if (isChecked) "待上传" else "已跳过",
                        style = MaterialTheme.typography.labelSmall,
                        color = Color.White,
                    )
                }
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(6.dp)
                        .size(32.dp)
                        .clip(CircleShape)
                        .background(Color.Black.copy(alpha = 0.45f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Checkbox(
                        checked = isChecked,
                        onCheckedChange = onToggleChecked,
                        colors = CheckboxDefaults.colors(
                            checkedColor = MaterialTheme.colorScheme.primary,
                            uncheckedColor = Color.White,
                            checkmarkColor = MaterialTheme.colorScheme.onPrimary,
                        ),
                    )
                }
            }
            Column(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            ) {
                Text(
                    text = displayName,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun CloudAlbumDetailScreen(
    album: PullAlbumSummaryDto,
    deviceId: String,
    defaultAlbumName: String,
    api: CoordinatorApi,
    thumbLoader: ThumbnailLoader,
    isChecked: Boolean,
    onToggleChecked: (Boolean) -> Unit,
    onBack: () -> Unit,
    onItemClick: (PullAssetItemDto, String) -> Unit,
) {
    val displayName = album.albumName?.takeIf { it.isNotBlank() } ?: "未归类 → $defaultAlbumName"
    val targetDir = formatTargetAlbumDir(album.albumName, defaultAlbumName)

    val items = remember(album.albumName) { mutableStateListOf<PullAssetItemDto>() }
    var isLoading by remember(album.albumName) { mutableStateOf(false) }
    var hasMore by remember(album.albumName) { mutableStateOf(true) }
    var cursorTakenAt by remember(album.albumName) { mutableStateOf<Long?>(null) }
    var cursorAssetId by remember(album.albumName) { mutableStateOf<String?>(null) }
    var loadError by remember(album.albumName) { mutableStateOf<String?>(null) }

    val gridState = rememberLazyGridState()
    val scope = rememberCoroutineScope()

    fun loadNextPage() {
        if (isLoading || !hasMore) return
        isLoading = true
        loadError = null
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    api.pullBatch(
                        deviceId = deviceId,
                        limit = 90,
                        cursorTakenAt = cursorTakenAt,
                        cursorAssetId = cursorAssetId,
                        selectedAlbums = listOf(album.albumName),
                        order = "DESC",
                    )
                }
            }
            result.onSuccess { batch ->
                items.addAll(batch.items)
                cursorTakenAt = batch.nextCursorTakenAt
                cursorAssetId = batch.nextCursorAssetId
                hasMore = batch.hasMore && batch.items.isNotEmpty()
            }.onFailure { err ->
                loadError = err.message ?: "加载相册照片失败"
                hasMore = false
            }
            isLoading = false
        }
    }

    LaunchedEffect(album.albumName) {
        loadNextPage()
    }

    val shouldLoadMore by remember {
        derivedStateOf {
            val layoutInfo = gridState.layoutInfo
            val lastVisible = layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            hasMore && !isLoading && items.isNotEmpty() && lastVisible >= items.size - 18
        }
    }
    LaunchedEffect(shouldLoadMore) {
        if (shouldLoadMore) loadNextPage()
    }

    Column(modifier = Modifier.fillMaxSize()) {
        // Detail Top Header
        Surface(tonalElevation = 2.dp, modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = onBack) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回相册列表")
                }
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = displayName,
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${album.missingCount} 项 · ${formatBytes(album.missingBytes)} · $targetDir",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier.padding(end = 4.dp),
                ) {
                    Text("同步", style = MaterialTheme.typography.labelMedium)
                    Checkbox(checked = isChecked, onCheckedChange = onToggleChecked)
                }
            }
        }

        if (loadError != null && items.isEmpty()) {
            Box(modifier = Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
                Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("加载失败：$loadError", color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                    Button(onClick = {
                        hasMore = true
                        loadNextPage()
                    }) { Text("重试") }
                }
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Fixed(3),
                state = gridState,
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(3.dp),
                horizontalArrangement = Arrangement.spacedBy(3.dp),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                items(items, key = { it.immichAssetId }) { item ->
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .aspectRatio(1f)
                            .clip(RoundedCornerShape(4.dp))
                            .clickable { onItemClick(item, targetDir) },
                    ) {
                        RemoteThumbnailImage(
                            loader = thumbLoader,
                            assetId = item.immichAssetId,
                            contentDescription = item.originalFilename,
                            size = "thumbnail",
                            modifier = Modifier.fillMaxSize(),
                        )
                        if (item.mediaType.equals("VIDEO", ignoreCase = true)) {
                            Icon(
                                imageVector = Icons.Rounded.PlayCircleFilled,
                                contentDescription = "视频",
                                tint = Color.White.copy(alpha = 0.9f),
                                modifier = Modifier
                                    .align(Alignment.BottomEnd)
                                    .padding(4.dp)
                                    .size(22.dp),
                            )
                        } else if (!item.livePhotoVideoId.isNullOrBlank()) {
                            Surface(
                                color = Color.Black.copy(alpha = 0.65f),
                                shape = RoundedCornerShape(4.dp),
                                modifier = Modifier
                                    .align(Alignment.BottomEnd)
                                    .padding(4.dp),
                            ) {
                                Text(
                                    text = "实况",
                                    color = Color.White,
                                    style = MaterialTheme.typography.labelSmall,
                                    modifier = Modifier.padding(horizontal = 5.dp, vertical = 1.dp),
                                )
                            }
                        }
                    }
                }

                if (isLoading) {
                    item(span = { GridItemSpan(maxLineSpan) }) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 16.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            CircularProgressIndicator(modifier = Modifier.size(24.dp), strokeWidth = 2.5.dp)
                        }
                    }
                } else if (!hasMore && items.isNotEmpty()) {
                    item(span = { GridItemSpan(maxLineSpan) }) {
                        Text(
                            text = "已加载全部 ${items.size} 项",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 12.dp),
                            textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun LocalAlbumDetailScreen(
    album: LocalAlbumSummary,
    thumbLoader: ThumbnailLoader,
    isChecked: Boolean,
    onToggleChecked: (Boolean) -> Unit,
    onBack: () -> Unit,
    onItemClick: (LocalMediaItem) -> Unit,
) {
    val displayName = album.albumName?.takeIf { it.isNotBlank() } ?: "未分类"

    Column(modifier = Modifier.fillMaxSize()) {
        Surface(tonalElevation = 2.dp, modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = onBack) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回相册列表")
                }
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "本机 · $displayName",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "待上传 ${album.count} 项 · ${formatBytes(album.totalBytes)}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier.padding(end = 4.dp),
                ) {
                    Text("上传", style = MaterialTheme.typography.labelMedium)
                    Checkbox(checked = isChecked, onCheckedChange = onToggleChecked)
                }
            }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(3),
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(3.dp),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            items(album.items, key = { it.localId }) { item ->
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .aspectRatio(1f)
                        .clip(RoundedCornerShape(4.dp))
                        .clickable { onItemClick(item) },
                ) {
                    LocalThumbnailImage(
                        loader = thumbLoader,
                        uri = item.contentUri,
                        contentDescription = item.displayName,
                        modifier = Modifier.fillMaxSize(),
                    )
                    if (item.mediaType.equals("VIDEO", ignoreCase = true)) {
                        Icon(
                            imageVector = Icons.Rounded.PlayCircleFilled,
                            contentDescription = "视频",
                            tint = Color.White.copy(alpha = 0.9f),
                            modifier = Modifier
                                .align(Alignment.BottomEnd)
                                .padding(4.dp)
                                .size(22.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun DeletedCandidatesOverviewCard(
    candidates: List<DeletedCandidateDto>,
    requiresConfirm: Boolean,
    confirmReason: String?,
    thumbLoader: ThumbnailLoader,
    enabled: Boolean,
    onToggleEnabled: (Boolean) -> Unit,
    onClick: () -> Unit,
) {
    val previewStrip = remember(candidates) { candidates.take(4) }

    OutlinedCard(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "本机已删 · 待留存（${candidates.size} 项）",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.error,
                    )
                    Text(
                        text = if (enabled) {
                            "同步时将安全归档至 Immich 留存相册（非物理删除），点击查看全部"
                        } else {
                            "已跳过本次归档留存，点击可查看待留存列表"
                        },
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Checkbox(
                    checked = enabled,
                    onCheckedChange = onToggleEnabled,
                )
            }

            if (requiresConfirm) {
                Text(
                    text = "⚠️ 触发删除熔断保护：${confirmReason ?: "数量超过安全阈值，执行同步时需二次确认"}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                previewStrip.forEachIndexed { idx, item ->
                    val isLastOverflow = idx == previewStrip.lastIndex && candidates.size > previewStrip.size
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .aspectRatio(1f)
                            .clip(RoundedCornerShape(8.dp)),
                    ) {
                        RemoteThumbnailImage(
                            loader = thumbLoader,
                            assetId = item.immichAssetId,
                            contentDescription = item.originalFilename,
                            size = "thumbnail",
                            modifier = Modifier.fillMaxSize(),
                        )
                        if (isLastOverflow) {
                            Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(Color.Black.copy(alpha = 0.52f)),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "+${candidates.size - previewStrip.size}",
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.Bold,
                                    color = Color.White,
                                )
                            }
                        }
                    }
                }
                repeat((4 - previewStrip.size).coerceAtLeast(0)) {
                    Spacer(modifier = Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun DeletedCandidatesDetailScreen(
    candidates: List<DeletedCandidateDto>,
    requiresConfirm: Boolean,
    confirmReason: String?,
    thumbLoader: ThumbnailLoader,
    isChecked: Boolean,
    onToggleChecked: (Boolean) -> Unit,
    onBack: () -> Unit,
    onItemClick: (DeletedCandidateDto) -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        Surface(tonalElevation = 2.dp, modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 8.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回相册列表")
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "本机已删 · 待留存",
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = MaterialTheme.colorScheme.error,
                        )
                        Text(
                            text = "共 ${candidates.size} 项 · 仅归档至留存相册，不会物理删除原图",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.padding(end = 4.dp),
                    ) {
                        Text("留存", style = MaterialTheme.typography.labelMedium)
                        Checkbox(checked = isChecked, onCheckedChange = onToggleChecked)
                    }
                }
                if (requiresConfirm) {
                    Text(
                        text = "⚠️ 触发删除熔断：${confirmReason ?: "数量超过安全阈值，执行同步时需二次确认"}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.padding(start = 16.dp, end = 16.dp, bottom = 10.dp),
                    )
                }
            }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(3),
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(3.dp),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            items(candidates, key = { "${it.localId}:${it.immichAssetId}" }) { item ->
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .aspectRatio(1f)
                        .clip(RoundedCornerShape(4.dp))
                        .clickable { onItemClick(item) },
                ) {
                    RemoteThumbnailImage(
                        loader = thumbLoader,
                        assetId = item.immichAssetId,
                        contentDescription = item.originalFilename,
                        size = "thumbnail",
                        modifier = Modifier.fillMaxSize(),
                    )
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopStart)
                            .padding(4.dp)
                            .clip(RoundedCornerShape(4.dp))
                            .background(MaterialTheme.colorScheme.error.copy(alpha = 0.85f))
                            .padding(horizontal = 4.dp, vertical = 1.dp),
                    ) {
                        Text(
                            text = "待留存",
                            style = MaterialTheme.typography.labelSmall,
                            color = Color.White,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun PendingCleanupOverviewCard(
    items: List<PendingLocalCleanupDto>,
    localById: Map<String, LocalMediaItem>,
    thumbLoader: ThumbnailLoader,
    isBusy: Boolean,
    onOpenDetail: () -> Unit,
    onCleanAll: () -> Unit,
) {
    val previewStrip = items.take(4)
    ElevatedCard(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onOpenDetail),
        shape = RoundedCornerShape(16.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.42f))
                .padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "其他设备已删 · 本机待清理（${items.size} 项）",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                    Text(
                        text = "已在其他设备移入留存区，常规同步不会自动删除；点击可逐张复核或一键清理本机副本",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                TextButton(
                    onClick = onCleanAll,
                    enabled = !isBusy,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                ) {
                    Text("一键清理", color = MaterialTheme.colorScheme.error)
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                previewStrip.forEachIndexed { idx, item ->
                    val isLastOverflow = idx == previewStrip.lastIndex && items.size > previewStrip.size
                    val local = localById[item.localId]
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .aspectRatio(1f)
                            .clip(RoundedCornerShape(8.dp)),
                    ) {
                        if (local != null) {
                            LocalThumbnailImage(
                                loader = thumbLoader,
                                uri = local.contentUri,
                                contentDescription = item.originalFilename,
                                targetPx = 256,
                                modifier = Modifier.fillMaxSize(),
                            )
                        } else {
                            RemoteThumbnailImage(
                                loader = thumbLoader,
                                assetId = item.immichAssetId,
                                contentDescription = item.originalFilename,
                                size = "thumbnail",
                                modifier = Modifier.fillMaxSize(),
                            )
                        }
                        if (isLastOverflow) {
                            Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(Color.Black.copy(alpha = 0.52f)),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "+${items.size - previewStrip.size}",
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.Bold,
                                    color = Color.White,
                                )
                            }
                        }
                    }
                }
                repeat((4 - previewStrip.size).coerceAtLeast(0)) {
                    Spacer(modifier = Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun PendingCleanupDetailScreen(
    items: List<PendingLocalCleanupDto>,
    localById: Map<String, LocalMediaItem>,
    thumbLoader: ThumbnailLoader,
    isBusy: Boolean,
    onBack: () -> Unit,
    onItemClick: (PendingLocalCleanupDto) -> Unit,
    onCleanSelected: (List<String>) -> Unit,
) {
    val allIds = remember(items) { items.map { it.localId }.toSet() }
    var selectedIds by remember(items) { mutableStateOf(allIds) }

    LaunchedEffect(items.isEmpty()) {
        if (items.isEmpty()) onBack()
    }

    Column(modifier = Modifier.fillMaxSize()) {
        Surface(tonalElevation = 2.dp, modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = onBack) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回相册列表")
                }
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "其他设备已删 · 本机待清理",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                    Text(
                        text = "已选 ${selectedIds.size} / ${items.size} 项 · 清理仅删除本机副本（云端留存区不受影响）",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                TextButton(
                    onClick = {
                        selectedIds = if (selectedIds.size == allIds.size) emptySet() else allIds
                    },
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                ) {
                    Text(if (selectedIds.size == allIds.size) "全不选" else "全选")
                }
            }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(3),
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentPadding = PaddingValues(3.dp),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            items(items, key = { "clean:${it.localId}:${it.immichAssetId}" }) { item ->
                val checked = item.localId in selectedIds
                val local = localById[item.localId]
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .aspectRatio(1f)
                        .clip(RoundedCornerShape(4.dp))
                        .clickable { onItemClick(item) },
                ) {
                    if (local != null) {
                        LocalThumbnailImage(
                            loader = thumbLoader,
                            uri = local.contentUri,
                            contentDescription = item.originalFilename,
                            targetPx = 300,
                            modifier = Modifier.fillMaxSize(),
                        )
                    } else {
                        RemoteThumbnailImage(
                            loader = thumbLoader,
                            assetId = item.immichAssetId,
                            contentDescription = item.originalFilename,
                            size = "thumbnail",
                            modifier = Modifier.fillMaxSize(),
                        )
                    }
                    Checkbox(
                        checked = checked,
                        onCheckedChange = { c ->
                            selectedIds = if (c) selectedIds + item.localId else selectedIds - item.localId
                        },
                        colors = CheckboxDefaults.colors(
                            checkedColor = MaterialTheme.colorScheme.error,
                            uncheckedColor = Color.White,
                        ),
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(2.dp),
                    )
                }
            }
        }

        Surface(tonalElevation = 3.dp, shadowElevation = 6.dp, modifier = Modifier.fillMaxWidth()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 10.dp),
            ) {
                Button(
                    onClick = { onCleanSelected(selectedIds.toList()) },
                    enabled = !isBusy && selectedIds.isNotEmpty(),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.error,
                        contentColor = Color.White,
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp),
                ) {
                    Icon(Icons.Rounded.DeleteOutline, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    Text("清理选中的 ${selectedIds.size} 张本机副本")
                }
            }
        }
    }
}

@Composable
private fun AssetLightboxDialog(
    target: LightboxTarget,
    thumbLoader: ThumbnailLoader,
    onDismiss: () -> Unit,
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.94f)
                .clip(RoundedCornerShape(20.dp)),
            tonalElevation = 6.dp,
        ) {
            Column {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 240.dp, max = 460.dp)
                        .background(Color.Black),
                    contentAlignment = Alignment.Center,
                ) {
                    when (target) {
                        is LightboxTarget.Remote -> RemoteThumbnailImage(
                            loader = thumbLoader,
                            assetId = target.item.immichAssetId,
                            contentDescription = target.item.originalFilename,
                            size = "preview",
                            contentScale = ContentScale.Fit,
                            modifier = Modifier.fillMaxSize(),
                        )

                        is LightboxTarget.Local -> LocalThumbnailImage(
                            loader = thumbLoader,
                            uri = target.item.contentUri,
                            contentDescription = target.item.displayName,
                            targetPx = 1080,
                            contentScale = ContentScale.Fit,
                            modifier = Modifier.fillMaxSize(),
                        )

                        is LightboxTarget.Deleted -> RemoteThumbnailImage(
                            loader = thumbLoader,
                            assetId = target.item.immichAssetId,
                            contentDescription = target.item.originalFilename,
                            size = "preview",
                            contentScale = ContentScale.Fit,
                            modifier = Modifier.fillMaxSize(),
                        )

                        is LightboxTarget.PendingCleanup -> {
                            val local = target.local
                            if (local != null) {
                                LocalThumbnailImage(
                                    loader = thumbLoader,
                                    uri = local.contentUri,
                                    contentDescription = target.item.originalFilename,
                                    targetPx = 1080,
                                    contentScale = ContentScale.Fit,
                                    modifier = Modifier.fillMaxSize(),
                                )
                            } else {
                                RemoteThumbnailImage(
                                    loader = thumbLoader,
                                    assetId = target.item.immichAssetId,
                                    contentDescription = target.item.originalFilename,
                                    size = "preview",
                                    contentScale = ContentScale.Fit,
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }
                        }
                    }
                    IconButton(
                        onClick = onDismiss,
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(8.dp)
                            .clip(CircleShape)
                            .background(Color.Black.copy(alpha = 0.5f)),
                    ) {
                        Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = Color.White)
                    }
                }

                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    when (target) {
                        is LightboxTarget.Remote -> {
                            Text(
                                text = target.item.originalFilename,
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = "目标目录：${target.targetDir}  ·  ${formatBytes(target.item.fileSize)}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            val mediaLabel = if (!target.item.livePhotoVideoId.isNullOrBlank()) {
                                "LIVE PHOTO"
                            } else {
                                target.item.mediaType
                            }
                            Text(
                                text = "拍摄时间：${formatPreviewDateTime(target.item.canonicalTakenAt)}  ·  $mediaLabel  ·  EXIF: ${target.item.exifStatus}",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }

                        is LightboxTarget.Local -> {
                            Text(
                                text = target.item.displayName,
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = "本机相册：${target.item.bucketName ?: "未分类"}  ·  ${formatBytes(target.item.fileSize)}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            Text(
                                text = "拍摄时间：${formatPreviewDateTime(target.item.takenAtSeconds)}  ·  ${target.item.mediaType}",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }

                        is LightboxTarget.Deleted -> {
                            Text(
                                text = target.item.originalFilename,
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = "状态：本机已删除，同步后将移入 Immich 留存相册（不物理删除）",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.error,
                            )
                            Text(
                                text = "拍摄时间：${formatPreviewDateTime(target.item.canonicalTakenAt)}  ·  Asset ID: ${target.item.immichAssetId.take(12)}...",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }

                        is LightboxTarget.PendingCleanup -> {
                            Text(
                                text = target.item.originalFilename,
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = "状态：其他设备已移入留存区（清理仅删除本机副本，云端留存区不受影响）",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.tertiary,
                            )
                            Text(
                                text = "Local ID: ${target.item.localId}  ·  Asset ID: ${target.item.immichAssetId.take(12)}...",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun formatPreviewDateTime(epochSec: Long): String {
    if (epochSec <= 0L) return "-"
    return SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault()).format(Date(epochSec * 1000L))
}
