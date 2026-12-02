package com.immichmeshsync.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Lightweight `dataSync` Foreground Service that keeps large multi-thousand-asset syncs alive
 * when the user switches away from the app, while displaying throttled live progress in the
 * system notification shade.
 */
class SyncForegroundService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }

            ACTION_START, ACTION_UPDATE, null -> {
                val phase = intent?.getStringExtra(EXTRA_PHASE) ?: "同步进行中..."
                val current = intent?.getIntExtra(EXTRA_CURRENT, 0) ?: 0
                val total = intent?.getIntExtra(EXTRA_TOTAL, 0) ?: 0
                val detail = intent?.getStringExtra(EXTRA_DETAIL) ?: ""
                val notification = buildNotification(phase, current, total, detail)
                if (intent?.action == ACTION_UPDATE && isRunning) {
                    val nm = getSystemService(NotificationManager::class.java)
                    nm?.notify(NOTIFICATION_ID, notification)
                } else {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        startForeground(
                            NOTIFICATION_ID,
                            notification,
                            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
                        )
                    } else {
                        startForeground(NOTIFICATION_ID, notification)
                    }
                    isRunning = true
                }
            }
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15+ dataSync FGS time limit safety: gracefully release foreground status
        stopForeground(STOP_FOREGROUND_REMOVE)
        isRunning = false
        stopSelf(startId)
    }

    override fun onDestroy() {
        isRunning = false
        super.onDestroy()
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "相册后台同步",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "用于在切后台期间保持 Immich Mesh Sync 相册同步不断流并显示实时进度"
                setShowBadge(false)
            }
            nm.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(
        phase: String,
        current: Int,
        total: Int,
        detail: String,
    ): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(
            this,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val text = buildString {
            append(phase)
            if (total > 0) {
                append(" (")
                append(current)
                append("/")
                append(total)
                append(")")
            }
            if (detail.isNotBlank()) {
                append(" · ")
                append(detail)
            }
        }

        val builder = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Immich Mesh Sync 同步中")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(pi)

        if (total > 0) {
            builder.setProgress(total, current.coerceIn(0, total), false)
        } else {
            builder.setProgress(0, 0, true)
        }

        return builder.build()
    }

    companion object {
        private const val CHANNEL_ID = "immich_mesh_sync_channel"
        private const val NOTIFICATION_ID = 202611
        private const val ACTION_START = "com.immichmeshsync.android.action.FGS_START"
        private const val ACTION_UPDATE = "com.immichmeshsync.android.action.FGS_UPDATE"
        private const val ACTION_STOP = "com.immichmeshsync.android.action.FGS_STOP"
        private const val EXTRA_PHASE = "phase"
        private const val EXTRA_CURRENT = "current"
        private const val EXTRA_TOTAL = "total"
        private const val EXTRA_DETAIL = "detail"

        @Volatile
        private var isRunning: Boolean = false

        @Volatile
        private var lastUpdateMs: Long = 0L

        fun start(context: Context, phase: String = "正在准备同步..."): Boolean {
            lastUpdateMs = 0L
            return runCatching {
                val intent = Intent(context, SyncForegroundService::class.java).apply {
                    action = ACTION_START
                    putExtra(EXTRA_PHASE, phase)
                }
                context.startForegroundService(intent)
                true
            }.getOrDefault(false)
        }

        fun update(
            context: Context,
            phase: String,
            current: Int,
            total: Int,
            detail: String = "",
        ) {
            if (!isRunning) return
            val now = System.currentTimeMillis()
            val isFinal = total > 0 && current >= total
            if (!isFinal && now - lastUpdateMs < 1200L) return
            lastUpdateMs = now
            runCatching {
                val intent = Intent(context, SyncForegroundService::class.java).apply {
                    action = ACTION_UPDATE
                    putExtra(EXTRA_PHASE, phase)
                    putExtra(EXTRA_CURRENT, current)
                    putExtra(EXTRA_TOTAL, total)
                    putExtra(EXTRA_DETAIL, detail)
                }
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            lastUpdateMs = 0L
            if (!isRunning) return
            runCatching {
                val intent = Intent(context, SyncForegroundService::class.java).apply {
                    action = ACTION_STOP
                }
                context.startService(intent)
            }
        }
    }
}
