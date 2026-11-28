import { common, wantAgent, WantAgent } from '@kit.AbilityKit';
import { backgroundTaskManager } from '@kit.BackgroundTasksKit';
import { notificationManager } from '@kit.NotificationKit';

/**
 * Manages a HarmonyOS `DATA_TRANSFER` continuous background task + throttled live notification
 * so long-running photo/video syncs keep transferring smoothly even when the app is minimized.
 */
export class BackgroundKeepAlive {
  private running: boolean = false;
  private notificationId: number = 202601;
  private slotType: notificationManager.SlotType = notificationManager.SlotType.SERVICE_INFORMATION;
  private supportsDownloadTemplate: boolean = false;
  private cachedWantAgent: WantAgent | null = null;
  private lastNotifyMs: number = 0;

  async start(context: common.UIAbilityContext, onLog?: (msg: string) => void): Promise<boolean> {
    if (this.running) {
      return true;
    }

    try {
      const enabled: boolean = await notificationManager.isNotificationEnabled();
      if (!enabled) {
        try {
          await notificationManager.requestEnableNotification(context);
        } catch (_) {
          // User declined or already prompted; continuous task can still run
        }
      }
    } catch (_) {
      // Best-effort notification check
    }

    try {
      this.supportsDownloadTemplate = await notificationManager.isSupportTemplate('downloadTemplate');
    } catch (_) {
      this.supportsDownloadTemplate = false;
    }

    try {
      const bundleName: string = context.abilityInfo.bundleName || 'com.6622.immichmeshsync';
      const abilityName: string = context.abilityInfo.name || 'EntryAbility';
      const agentInfo: wantAgent.WantAgentInfo = {
        wants: [
          {
            bundleName: bundleName,
            abilityName: abilityName
          }
        ],
        actionType: wantAgent.OperationType.START_ABILITY,
        requestCode: 0,
        actionFlags: [wantAgent.WantAgentFlags.UPDATE_PRESENT_FLAG]
      };
      const agent: WantAgent = await wantAgent.getWantAgent(agentInfo);
      this.cachedWantAgent = agent;

      const modes: string[] = ['dataTransfer'];
      const taskInfo: backgroundTaskManager.ContinuousTaskNotification =
        await backgroundTaskManager.startBackgroundRunning(context, modes, agent);
      if (taskInfo !== null && taskInfo !== undefined) {
        if (taskInfo.notificationId > 0) {
          this.notificationId = taskInfo.notificationId;
        }
        if (taskInfo.slotType !== undefined) {
          this.slotType = taskInfo.slotType;
        }
      }
      this.running = true;
      this.lastNotifyMs = 0;
      if (onLog !== undefined) {
        onLog('🔋 已启用鸿蒙后台数据传输保活（切后台期间同步不会中断）');
      }
      return true;
    } catch (err) {
      this.running = false;
      if (onLog !== undefined) {
        const msg: string = err instanceof Error ? err.message : String(err);
        onLog(`ℹ️ 后台长时保活未激活（将继续在前台同步）：${msg}`);
      }
      return false;
    }
  }

  updateProgress(phase: string, current: number, total: number, detail: string): void {
    if (!this.running) {
      return;
    }
    const now: number = Date.now();
    const isFinal: boolean = total > 0 && current >= total;
    if (!isFinal && now - this.lastNotifyMs < 1500) {
      return;
    }
    this.lastNotifyMs = now;

    const pct: number = total > 0 ? Math.min(100, Math.max(0, Math.floor((current * 100) / total))) : 0;
    const textLine: string = total > 0 ? `${phase} (${current}/${total})` : phase;

    try {
      const req: notificationManager.NotificationRequest = {
        id: this.notificationId,
        notificationSlotType: this.slotType,
        isOngoing: true,
        isUnremovable: false,
        content: {
          notificationContentType: notificationManager.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
          normal: {
            title: 'Immich Mesh Sync 同步中',
            text: textLine,
            additionalText: detail.length > 0 ? detail : (total > 0 ? `${pct}%` : '')
          }
        }
      };
      if (this.cachedWantAgent !== null) {
        req.wantAgent = this.cachedWantAgent;
      }
      if (this.supportsDownloadTemplate && total > 0) {
        const tmplData: Record<string, Object> = {
          'title': 'Immich Mesh Sync 同步中',
          'fileName': textLine,
          'progressValue': pct,
          'progressMaxValue': 100
        };
        req.template = {
          name: 'downloadTemplate',
          data: tmplData
        };
      }
      notificationManager.publish(req).catch(() => {});
    } catch (_) {
      // Best-effort notification progress update
    }
  }

  async stop(context: common.UIAbilityContext): Promise<void> {
    if (!this.running) {
      return;
    }
    this.running = false;
    try {
      await notificationManager.cancel(this.notificationId);
    } catch (_) {
      // ignore cancel failure
    }
    try {
      await backgroundTaskManager.stopBackgroundRunning(context);
    } catch (_) {
      // ignore stop failure
    }
    this.cachedWantAgent = null;
  }
}
