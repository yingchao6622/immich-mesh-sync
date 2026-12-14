import { common } from '@kit.AbilityKit';
import { promptAction, window } from '@kit.ArkUI';
import { photoAccessHelper } from '@kit.MediaLibraryKit';
import { LogsTab } from '../components/LogsTab';
import { PreviewTab } from '../components/PreviewTab';
import { SettingsTab } from '../components/SettingsTab';
import { SyncTab } from '../components/SyncTab';
import {
  BootstrapResponse,
  DeletedCandidateDto,
  HealthResponse,
  LocalMediaItem,
  LogEntry,
  ManifestResponse,
  PendingLocalCleanupDto,
  SyncOptions,
  SyncPlan,
  SyncProgress,
  SyncRunState,
  SyncSettings
} from '../models/SyncModels';
import { BackgroundKeepAlive } from '../services/BackgroundKeepAlive';
import { CoordinatorApi } from '../services/CoordinatorApi';
import { GalleryRepository } from '../services/GalleryRepository';
import { SettingsStore } from '../services/SettingsStore';
import { SyncRunner } from '../services/SyncRunner';
import { ThumbnailCache } from '../services/ThumbnailCache';
import { formatLogTime, formatSpeed, toErrorMessage } from '../utils/Formatters';

@Entry
@Component
struct Index {
  @State currentTab: number = 0;
  @State hasPermissions: boolean = false;
  @State settings: SyncSettings = new SyncSettings();
  @State options: SyncOptions = new SyncOptions();
  @State progress: SyncProgress = new SyncProgress();
  @State plan: SyncPlan | null = null;
  @State isBusy: boolean = false;
  @State isPaused: boolean = false;
  @State healthSummary: string = '尚未检测服务连接';
  @State logs: LogEntry[] = [];

  private context: common.UIAbilityContext | null = null;
  private settingsStore: SettingsStore | null = null;
  private gallery: GalleryRepository | null = null;
  private runner: SyncRunner | null = null;
  private thumbCache: ThumbnailCache | null = null;
  private keepAlive: BackgroundKeepAlive = new BackgroundKeepAlive();
  private logSeq: number = 1;

  aboutToAppear(): void {
    this.bootstrapServices();
  }

  aboutToDisappear(): void {
    if (this.context !== null) {
      this.keepAlive.stop(this.context).catch(() => {});
    }
    if (this.thumbCache !== null) {
      this.thumbCache.clearMemory();
    }
  }

  private async bootstrapServices(): Promise<void> {
    const ctx: common.UIAbilityContext | undefined = AppStorage.get<common.UIAbilityContext>('abilityContext');
    if (ctx === undefined) {
      this.appendLog('❌ 无法获取 UIAbilityContext');
      return;
    }
    this.context = ctx;
    this.settingsStore = new SettingsStore(ctx);
    this.gallery = new GalleryRepository(ctx);
    this.runner = new SyncRunner(ctx, this.gallery);

    this.settings = await this.settingsStore.load();
    this.rebuildThumbnailCache();
    this.hasPermissions = await this.gallery.hasGalleryPermissions();
    this.appendLog(`🚀 Immich Mesh Sync HarmonyOS 客户端已启动（设备 ID：${this.settings.deviceId}）`);
  }

  private rebuildThumbnailCache(): void {
    if (this.context === null) {
      return;
    }
    if (this.thumbCache !== null) {
      this.thumbCache.clearMemory();
    }
    const api: CoordinatorApi = new CoordinatorApi(this.settings.serverUrl, this.settings.syncToken);
    this.thumbCache = new ThumbnailCache(this.context, api);
  }

  private appendLog(msg: string): void {
    const entry: LogEntry = new LogEntry(this.logSeq++, formatLogTime(), msg);
    const next: LogEntry[] = [entry].concat(this.logs);
    if (next.length > 400) {
      this.logs = next.slice(0, 400);
    } else {
      this.logs = next;
    }
  }

  private showToast(msg: string): void {
    try {
      promptAction.showToast({ message: msg, duration: 2200 });
    } catch (_) {
      // ignore toast failure
    }
  }

  private setKeepScreenOn(enable: boolean): void {
    const mainWin: window.Window | undefined = AppStorage.get<window.Window>('mainWindow');
    if (mainWin !== undefined) {
      mainWin.setWindowKeepScreenOn(enable).catch(() => {});
    }
  }

  private validateConfig(): boolean {
    if (this.settings.serverUrl.trim().length === 0 || this.settings.syncToken.trim().length === 0) {
      this.showToast('请先在「设置」中填写协调服务地址和同步密钥');
      this.currentTab = 3;
      return false;
    }
    return true;
  }

  private async handleRequestPermissions(): Promise<void> {
    if (this.gallery === null) {
      return;
    }
    const granted: boolean = await this.gallery.requestGalleryPermissions();
    this.hasPermissions = granted;
    if (granted) {
      this.appendLog('✅ 已获得图库读写权限');
      this.showToast('图库权限已授权');
    } else {
      this.appendLog('⚠️ 未获得完整图库读写权限，请检查系统设置或调试签名 ACL 配置');
      this.showToast('图库权限未授予');
    }
  }

  private async handleSaveSettings(updated: SyncSettings): Promise<void> {
    this.settings = updated;
    if (this.settingsStore !== null) {
      await this.settingsStore.save(updated);
    }
    this.rebuildThumbnailCache();
    this.appendLog('💾 设置已保存');
    this.showToast('设置已保存');
  }

  private async handleTestConnection(): Promise<void> {
    if (!this.validateConfig()) {
      return;
    }
    this.isBusy = true;
    try {
      const api: CoordinatorApi = new CoordinatorApi(this.settings.serverUrl, this.settings.syncToken);
      const h: HealthResponse = await api.healthCheck();
      const ver: string = h.immich_version || '未知版本';
      const tracked: number = h.tracked_assets || 0;
      const summary: string = h.immich_reachable
        ? `✅ 协调服务正常 · Immich ${ver} 可达 · 已索引 ${tracked} 项资产`
        : `⚠️ 协调服务正常，但无法连接上游 Immich`;
      this.healthSummary = summary;
      this.appendLog(summary);
      this.showToast(h.immich_reachable ? '连接成功' : 'Immich 不可达');
    } catch (err) {
      const msg: string = toErrorMessage(err as Object);
      this.healthSummary = `❌ 连接失败：${msg}`;
      this.appendLog(this.healthSummary);
      this.showToast('连接失败');
    } finally {
      this.isBusy = false;
    }
  }

  private async handleBootstrapImmich(): Promise<void> {
    if (!this.validateConfig()) {
      return;
    }
    this.isBusy = true;
    this.appendLog('🔄 正在刷新协调服务的 Immich 云端资产与相册索引...');
    try {
      const api: CoordinatorApi = new CoordinatorApi(this.settings.serverUrl, this.settings.syncToken);
      const res: BootstrapResponse = await api.bootstrapImmich();
      const prunedCount: number = res.pruned_count || 0;
      const prunedPart: string = prunedCount > 0 ? ` / 清理幽灵 ${prunedCount}` : '';
      const msg: string = `✅ 索引刷新完成：同步 ${res.imported_or_updated} 项（活跃 ${res.active_count} / 归档 ${res.archived_count}${prunedPart}）`;
      this.healthSummary = msg;
      this.plan = null;
      this.appendLog(msg);
      this.showToast('云端索引刷新完成');
    } catch (err) {
      const msg: string = `❌ 索引刷新失败：${toErrorMessage(err as Object)}`;
      this.appendLog(msg);
      this.showToast('索引刷新失败');
    } finally {
      this.isBusy = false;
    }
  }

  private async handleScanPreview(): Promise<void> {
    if (!this.validateConfig() || this.runner === null) {
      return;
    }
    if (!this.hasPermissions) {
      await this.handleRequestPermissions();
      if (!this.hasPermissions) {
        return;
      }
    }
    this.isBusy = true;
    this.isPaused = false;
    try {
      const scannedPlan: SyncPlan = await this.runner.scanAndPreview(
        this.settings,
        (p: SyncProgress) => {
          this.progress = p;
        },
        (msg: string) => this.appendLog(msg)
      );
      this.plan = scannedPlan;
      const nextOpt: SyncOptions = this.options.clone();
      nextOpt.selectedPullAlbumKeys = null;
      nextOpt.selectedUploadAlbumKeys = null;
      this.options = nextOpt;
      this.showToast('预览扫描完成');
      this.currentTab = 1;
    } catch (err) {
      this.appendLog(`❌ 扫描失败：${toErrorMessage(err as Object)}`);
      this.showToast('扫描失败');
    } finally {
      this.isBusy = false;
    }
  }

  private confirmDeletesDialog(candidates: DeletedCandidateDto[], reason: string | null): Promise<boolean> {
    return new Promise<boolean>((resolve: (allow: boolean) => void) => {
      const msg: string =
        `检测到本机删除了 ${candidates.length} 张照片` +
        (reason !== null && reason.length > 0 ? `（${reason}）` : '') +
        '。\n确认后将移入 Immich 留存相册（不会永久删除原图），取消则跳过本次删除归档。';

      AlertDialog.show({
        title: '⚠️ 删除熔断确认',
        message: msg,
        autoCancel: false,
        alignment: DialogAlignment.Center,
        primaryButton: {
          value: '跳过删除',
          fontColor: '#475569',
          action: () => resolve(false)
        },
        secondaryButton: {
          value: '确认移入留存',
          fontColor: '#DC2626',
          action: () => resolve(true)
        },
        cancel: () => resolve(false)
      });
    });
  }

  private async handleStartSync(): Promise<void> {
    if (!this.validateConfig() || this.runner === null) {
      return;
    }
    if (!this.hasPermissions) {
      await this.handleRequestPermissions();
      if (!this.hasPermissions) {
        return;
      }
    }
    this.currentTab = 0;
    this.isBusy = true;
    this.isPaused = false;
    if (this.settings.keepScreenOn) {
      this.setKeepScreenOn(true);
    }
    if (this.context !== null) {
      await this.keepAlive.start(this.context, (msg: string) => this.appendLog(msg));
    }

    try {
      await this.runner.executeSync(
        this.settings,
        this.options,
        this.plan,
        (p: SyncProgress) => {
          this.progress = p;
          this.isPaused = p.runState === SyncRunState.PAUSED;
          const speedLabel: string = p.speedBytesPerSec > 0 ? formatSpeed(p.speedBytesPerSec) : '';
          this.keepAlive.updateProgress(p.phase, p.current, p.total, speedLabel);
        },
        (msg: string) => this.appendLog(msg),
        async (candidates: DeletedCandidateDto[], reason: string | null) => {
          return await this.confirmDeletesDialog(candidates, reason);
        }
      );
      this.plan = null;
    } finally {
      if (this.context !== null) {
        await this.keepAlive.stop(this.context);
      }
      this.isBusy = false;
      this.isPaused = false;
      this.setKeepScreenOn(false);
    }
  }

  private async handleSyncCloudAlbums(): Promise<void> {
    if (!this.validateConfig() || this.runner === null || this.isBusy) {
      return;
    }
    if (!this.hasPermissions) {
      await this.handleRequestPermissions();
      if (!this.hasPermissions) {
        return;
      }
    }
    this.isBusy = true;
    this.isPaused = false;
    try {
      await this.runner.reconcileCloudAlbums(
        this.settings,
        (p: SyncProgress) => {
          this.progress = p;
        },
        (msg: string) => this.appendLog(msg)
      );
      this.showToast('云端相册归属核对完成');
    } catch (err) {
      this.appendLog(`❌ 同步云端相册归属失败：${toErrorMessage(err as Object)}`);
      this.showToast('云端相册核对失败');
    } finally {
      this.isBusy = false;
    }
  }

  private confirmCleanPendingLocalDialog(count: number): Promise<boolean> {
    return new Promise<boolean>((resolve: (allow: boolean) => void) => {
      AlertDialog.show({
        title: '🧹 确认清理本机副本',
        message:
          `确认将这 ${count} 项移入鸿蒙图库回收站（最近删除），并同步清理服务端设备记录吗？\n\n` +
          `这些照片已在其他设备删除并归档至云端 Immich 留存相册，本次操作仅清理本机副本，不会影响云端原图。`,
        autoCancel: false,
        alignment: DialogAlignment.Center,
        primaryButton: {
          value: '取消',
          fontColor: '#475569',
          action: () => resolve(false)
        },
        secondaryButton: {
          value: '确认清理本机',
          fontColor: '#E11D48',
          action: () => resolve(true)
        },
        cancel: () => resolve(false)
      });
    });
  }

  private async handleCleanPendingLocal(localIds: string[]): Promise<void> {
    if (!this.validateConfig() || this.gallery === null || this.plan === null || localIds.length === 0 || this.isBusy) {
      return;
    }
    if (!this.hasPermissions) {
      await this.handleRequestPermissions();
      if (!this.hasPermissions) {
        return;
      }
    }

    const confirmed: boolean = await this.confirmCleanPendingLocalDialog(localIds.length);
    if (!confirmed) {
      return;
    }

    const currentPlan: SyncPlan | null = this.plan;
    if (currentPlan === null) {
      return;
    }

    this.isBusy = true;
    try {
      const assetsToDelete: photoAccessHelper.PhotoAsset[] = [];
      const seenUris: Set<string> = new Set<string>();
      for (let i: number = 0; i < localIds.length; i++) {
        const lid: string = localIds[i];
        const localItem: LocalMediaItem | undefined = currentPlan.localById.get(lid);
        if (localItem !== undefined && localItem.photoAsset !== null && !seenUris.has(localItem.uri)) {
          seenUris.add(localItem.uri);
          assetsToDelete.push(localItem.photoAsset);
        }
      }

      if (assetsToDelete.length > 0) {
        try {
          await this.gallery.deleteLocalPhotoAssets(assetsToDelete);
        } catch (delErr) {
          const delMsg: string = toErrorMessage(delErr as Object);
          this.appendLog(`⚠️ 本机待清理操作已取消或未完成：${delMsg}`);
          this.showToast('已取消或未完成清理');
          return;
        }
      }

      const api: CoordinatorApi = new CoordinatorApi(this.settings.serverUrl, this.settings.syncToken);
      const acked: number = await api.ackCleaned(this.settings.deviceId.trim(), localIds);

      const cleanedSet: Set<string> = new Set<string>();
      for (let i: number = 0; i < localIds.length; i++) {
        cleanedSet.add(localIds[i]);
      }
      const remainingCleanup: PendingLocalCleanupDto[] = [];
      const prevCleanup: PendingLocalCleanupDto[] = currentPlan.manifest.pending_local_cleanup;
      for (let i: number = 0; i < prevCleanup.length; i++) {
        if (!cleanedSet.has(prevCleanup[i].local_id)) {
          remainingCleanup.push(prevCleanup[i]);
        }
      }
      const nextManifest: ManifestResponse = {
        manifest_id: currentPlan.manifest.manifest_id,
        need_hash_local_ids: currentPlan.manifest.need_hash_local_ids,
        deleted_candidates: currentPlan.manifest.deleted_candidates,
        requires_delete_confirm: currentPlan.manifest.requires_delete_confirm,
        delete_confirm_reason: currentPlan.manifest.delete_confirm_reason,
        pending_local_cleanup: remainingCleanup,
        pull_summary: currentPlan.manifest.pull_summary,
        restored_from_retention_count: currentPlan.manifest.restored_from_retention_count
      };
      const nextLocalItems: LocalMediaItem[] = [];
      const nextLocalById: Map<string, LocalMediaItem> = new Map<string, LocalMediaItem>();
      for (let i: number = 0; i < currentPlan.localItems.length; i++) {
        const it: LocalMediaItem = currentPlan.localItems[i];
        if (!cleanedSet.has(it.localId)) {
          nextLocalItems.push(it);
          nextLocalById.set(it.localId, it);
        }
      }
      this.plan = new SyncPlan(
        nextLocalItems,
        nextLocalById,
        currentPlan.availableStorageBytes,
        nextManifest,
        currentPlan.uploadCandidates,
        currentPlan.uploadCandidateBytes,
        currentPlan.uploadAlbums,
        currentPlan.pullPreviewItems
      );

      this.appendLog(
        `🧹 已安全清理本机副本 ${localIds.length} 项（系统移入回收站 ${assetsToDelete.length} 项 / 服务端确认 ${acked} 项）`
      );
      this.showToast(`已清理 ${localIds.length} 项本机副本`);
    } catch (err) {
      const msg: string = toErrorMessage(err as Object);
      this.appendLog(`❌ 清理本机副本失败：${msg}`);
      this.showToast('清理失败');
    } finally {
      this.isBusy = false;
    }
  }

  private handlePauseOrResume(): void {
    if (this.runner === null) {
      return;
    }
    if (this.runner.controller.isPaused()) {
      this.runner.controller.resume();
      this.isPaused = false;
    } else {
      this.runner.controller.pause();
      this.isPaused = true;
      this.showToast('正在等待当前文件完成后暂停...');
    }
  }

  private handleStopSync(): void {
    if (this.runner === null) {
      return;
    }
    this.runner.controller.cancel();
    this.isPaused = false;
    this.showToast('正在安全停止并保存已完成进度...');
  }

  @Builder
  TabItemBuilder(index: number, icon: string, label: string) {
    Column({ space: 2 }) {
      Text(icon)
        .fontSize(18)
      Text(label)
        .fontSize(11)
        .fontWeight(this.currentTab === index ? FontWeight.Bold : FontWeight.Normal)
        .fontColor(this.currentTab === index ? '#2563EB' : '#64748B')
    }
    .width('100%')
    .height(54)
    .justifyContent(FlexAlign.Center)
    .alignItems(HorizontalAlign.Center)
  }

  build() {
    Column() {
      // App top header bar
      Row() {
        Column({ space: 2 }) {
          Text('Immich Mesh Sync')
            .fontSize(19)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
          Text('HarmonyOS 原生图库双向同步 · v0.11.1')
            .fontSize(11)
            .fontColor('#64748B')
        }
        .alignItems(HorizontalAlign.Start)

        Blank()

        Text('鸿蒙纯血')
          .fontSize(11)
          .fontWeight(FontWeight.Medium)
          .fontColor('#1D4ED8')
          .padding({ left: 10, right: 10, top: 4, bottom: 4 })
          .backgroundColor('#EFF6FF')
          .borderRadius(99)
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 12, bottom: 10 })
      .backgroundColor(Color.White)

      Tabs({ barPosition: BarPosition.End, index: this.currentTab }) {
        TabContent() {
          SyncTab({
            hasPermissions: this.hasPermissions,
            progress: this.progress,
            plan: this.plan,
            isBusy: this.isBusy,
            isPaused: this.isPaused,
            healthSummary: this.healthSummary,
            onRequestPermissions: () => {
              this.handleRequestPermissions();
            },
            onTestConnection: () => {
              this.handleTestConnection();
            },
            onBootstrapImmich: () => {
              this.handleBootstrapImmich();
            },
            onScanPreview: () => {
              this.handleScanPreview();
            },
            onStartSync: () => {
              this.handleStartSync();
            },
            onPauseOrResume: () => {
              this.handlePauseOrResume();
            },
            onStopSync: () => {
              this.handleStopSync();
            },
            onOpenPreviewTab: () => {
              this.currentTab = 1;
            },
            onSyncCloudAlbums: () => {
              this.handleSyncCloudAlbums();
            }
          })
        }
        .tabBar(this.TabItemBuilder(0, '🔄', '同步'))

        TabContent() {
          PreviewTab({
            plan: this.plan,
            settings: this.settings,
            options: this.options,
            isBusy: this.isBusy,
            thumbCache: this.thumbCache,
            gallery: this.gallery,
            onOptionsChange: (next: SyncOptions) => {
              this.options = next;
            },
            onRescan: () => {
              this.handleScanPreview();
            },
            onStartSync: () => {
              this.handleStartSync();
            },
            onCleanPendingLocal: (localIds: string[]) => {
              this.handleCleanPendingLocal(localIds);
            }
          })
        }
        .tabBar(this.TabItemBuilder(1, '🖼', '预览'))

        TabContent() {
          LogsTab({
            logs: this.logs,
            onClearLogs: () => {
              this.logs = [];
            }
          })
        }
        .tabBar(this.TabItemBuilder(2, '📋', '日志'))

        TabContent() {
          SettingsTab({
            initialSettings: this.settings,
            isBusy: this.isBusy,
            onSave: (updated: SyncSettings) => {
              this.handleSaveSettings(updated);
            }
          })
        }
        .tabBar(this.TabItemBuilder(3, '⚙️', '设置'))
      }
      .layoutWeight(1)
      .barBackgroundColor(Color.White)
      .onChange((idx: number) => {
        this.currentTab = idx;
      })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }
}
