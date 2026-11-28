import {
  FailedSyncItem,
  SyncPlan,
  SyncProgress,
  SyncRunState,
  syncRunStateLabel
} from '../models/SyncModels';
import { formatBytes, formatSpeed } from '../utils/Formatters';

@Component
struct SyncStatTile {
  @Prop label: string = '';
  @Prop value: number = 0;
  @Prop accentColor: string = '#2563EB';

  build() {
    Column({ space: 4 }) {
      Text(`${this.value}`)
        .fontSize(20)
        .fontWeight(FontWeight.Bold)
        .fontColor(this.accentColor)
      Text(this.label)
        .fontSize(12)
        .fontColor('#64748B')
    }
    .layoutWeight(1)
    .padding({ top: 10, bottom: 10 })
    .backgroundColor('#F8FAFC')
    .borderRadius(12)
    .alignItems(HorizontalAlign.Center)
  }
}

@Component
export struct SyncTab {
  @Prop hasPermissions: boolean = false;
  @Link progress: SyncProgress;
  @Link plan: SyncPlan | null;
  @Prop isBusy: boolean = false;
  @Prop isPaused: boolean = false;
  @Prop healthSummary: string = '尚未检测服务连接';

  onRequestPermissions: () => void = () => {};
  onTestConnection: () => void = () => {};
  onBootstrapImmich: () => void = () => {};
  onScanPreview: () => void = () => {};
  onStartSync: () => void = () => {};
  onPauseOrResume: () => void = () => {};
  onStopSync: () => void = () => {};
  onOpenPreviewTab: () => void = () => {};
  onSyncCloudAlbums: () => void = () => {};

  private stateBadgeColor(state: SyncRunState): string {
    switch (state) {
      case SyncRunState.RUNNING:
      case SyncRunState.SCANNING:
        return '#2563EB';
      case SyncRunState.PAUSED:
      case SyncRunState.PAUSING:
        return '#D97706';
      case SyncRunState.COMPLETED:
        return '#059669';
      case SyncRunState.FAILED:
        return '#DC2626';
      case SyncRunState.CANCELLED:
        return '#64748B';
      default:
        return '#475569';
    }
  }

  build() {
    Scroll() {
      Column({ space: 14 }) {
        // Permission warning banner
        if (!this.hasPermissions) {
          Column({ space: 8 }) {
            Text('需要图库读写权限')
              .fontSize(15)
              .fontWeight(FontWeight.Bold)
              .fontColor('#92400E')
            Text('纯血鸿蒙同步需要授予 READ_IMAGEVIDEO / WRITE_IMAGEVIDEO（以及可选 MEDIA_LOCATION）权限，以扫描图库元数据并将云端照片写回系统相册。')
              .fontSize(13)
              .fontColor('#78350F')
              .lineHeight(19)
            Button('授予图库权限')
              .type(ButtonType.Capsule)
              .backgroundColor('#D97706')
              .fontColor(Color.White)
              .height(38)
              .onClick(() => this.onRequestPermissions())
          }
          .width('100%')
          .padding(16)
          .backgroundColor('#FEF3C7')
          .borderRadius(16)
          .alignItems(HorizontalAlign.Start)
        }

        // Hero sync status card
        Column({ space: 12 }) {
          Row() {
            Text('双向相册同步')
              .fontSize(18)
              .fontWeight(FontWeight.Bold)
              .fontColor('#0F172A')
            Blank()
            Text(syncRunStateLabel(this.progress.runState))
              .fontSize(12)
              .fontWeight(FontWeight.Medium)
              .fontColor(Color.White)
              .padding({ left: 10, right: 10, top: 4, bottom: 4 })
              .backgroundColor(this.stateBadgeColor(this.progress.runState))
              .borderRadius(99)
          }
          .width('100%')

          Text(this.progress.phase)
            .fontSize(14)
            .fontColor('#334155')
            .width('100%')

          if (this.progress.total > 0) {
            Progress({
              value: Math.min(this.progress.current, this.progress.total),
              total: this.progress.total,
              type: ProgressType.Linear
            })
              .width('100%')
              .height(8)
              .color('#2563EB')
              .backgroundColor('#E2E8F0')

            Row() {
              Text(`${this.progress.current} / ${this.progress.total}`)
                .fontSize(12)
                .fontColor('#64748B')
              Blank()
              Text(`${formatBytes(this.progress.bytesTransferred)} · ${formatSpeed(this.progress.speedBytesPerSec)}`)
                .fontSize(12)
                .fontColor('#2563EB')
                .fontWeight(FontWeight.Medium)
            }
            .width('100%')
          } else if (this.progress.bytesTransferred > 0) {
            Text(`已传输 ${formatBytes(this.progress.bytesTransferred)} · ${formatSpeed(this.progress.speedBytesPerSec)}`)
              .fontSize(12)
              .fontColor('#2563EB')
          }

          Row({ space: 8 }) {
            SyncStatTile({ label: '上传', value: this.progress.uploadedCount, accentColor: '#2563EB' })
            SyncStatTile({ label: '秒传', value: this.progress.linkedCount, accentColor: '#0D9488' })
            SyncStatTile({ label: '拉取', value: this.progress.pulledCount, accentColor: '#7C3AED' })
            SyncStatTile({ label: '留存', value: this.progress.archivedCount, accentColor: '#D97706' })
          }
          .width('100%')

          // Primary sync action controls
          if (!this.isBusy) {
            Column({ space: 10 }) {
              Button('1. 扫描并预览差异（只读安全）')
                .width('100%')
                .height(44)
                .type(ButtonType.Capsule)
                .backgroundColor('#2563EB')
                .fontColor(Color.White)
                .fontWeight(FontWeight.Medium)
                .onClick(() => this.onScanPreview())

              Button(this.plan !== null ? '2. 按预览计划开始同步' : '2. 直接执行双向同步')
                .width('100%')
                .height(44)
                .type(ButtonType.Capsule)
                .backgroundColor('#0F172A')
                .fontColor(Color.White)
                .fontWeight(FontWeight.Medium)
                .onClick(() => this.onStartSync())
            }
            .width('100%')
            .margin({ top: 4 })
          } else {
            Row({ space: 10 }) {
              Button(this.isPaused ? '继续同步' : '暂停')
                .layoutWeight(1)
                .height(42)
                .type(ButtonType.Capsule)
                .backgroundColor(this.isPaused ? '#059669' : '#D97706')
                .fontColor(Color.White)
                .onClick(() => this.onPauseOrResume())

              Button('安全停止')
                .layoutWeight(1)
                .height(42)
                .type(ButtonType.Capsule)
                .backgroundColor('#DC2626')
                .fontColor(Color.White)
                .onClick(() => this.onStopSync())
            }
            .width('100%')
            .margin({ top: 4 })
          }
        }
        .width('100%')
        .padding(16)
        .backgroundColor(Color.White)
        .borderRadius(16)
        .shadow({ radius: 10, color: '#0D000000', offsetY: 2 })

        // Preview quick summary card
        if (this.plan !== null) {
          Column({ space: 8 }) {
            Row() {
              Text('最新预览摘要')
                .fontSize(15)
                .fontWeight(FontWeight.Bold)
                .fontColor('#0F172A')
              Blank()
              Text('去选择相册 ›')
                .fontSize(13)
                .fontColor('#2563EB')
                .fontWeight(FontWeight.Medium)
                .onClick(() => this.onOpenPreviewTab())
            }
            .width('100%')

            Text(
              `本机图库 ${this.plan.localItems.length} 项 · 剩余空间 ${formatBytes(this.plan.availableStorageBytes)}`
            )
              .fontSize(13)
              .fontColor('#475569')
            Text(
              `待上传查重 ${this.plan.uploadCandidates.length} 项（${formatBytes(this.plan.uploadCandidateBytes)}）`
            )
              .fontSize(13)
              .fontColor('#2563EB')
            Text(
              `待拉取 ${this.plan.manifest.pull_summary.missing_count} 项 / ` +
              `${this.plan.manifest.pull_summary.albums.length} 个云端相册` +
              `（${formatBytes(this.plan.manifest.pull_summary.missing_total_bytes)}）`
            )
              .fontSize(13)
              .fontColor('#7C3AED')
            if (this.plan.manifest.deleted_candidates.length > 0) {
              Text(`本机已删除 ${this.plan.manifest.deleted_candidates.length} 项（将移入 Immich 留存相册）`)
                .fontSize(13)
                .fontColor('#D97706')
            }
          }
          .width('100%')
          .padding(16)
          .backgroundColor(Color.White)
          .borderRadius(16)
          .alignItems(HorizontalAlign.Start)
        }

        // Coordinator quick tools card
        Column({ space: 10 }) {
          Text('协调服务状态')
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
          Text(this.healthSummary)
            .fontSize(13)
            .fontColor('#475569')
            .lineHeight(18)

          Row({ space: 10 }) {
            Button('测试连接')
              .layoutWeight(1)
              .height(38)
              .type(ButtonType.Capsule)
              .backgroundColor('#EFF6FF')
              .fontColor('#1D4ED8')
              .enabled(!this.isBusy)
              .onClick(() => this.onTestConnection())

            Button('导入 Immich 历史索引')
              .layoutWeight(1)
              .height(38)
              .type(ButtonType.Capsule)
              .backgroundColor('#F0FDFA')
              .fontColor('#0F766E')
              .enabled(!this.isBusy)
              .onClick(() => this.onBootstrapImmich())
          }
          .width('100%')

          Button('同步云端相册归属（按 Immich 更新）')
            .width('100%')
            .height(38)
            .type(ButtonType.Capsule)
            .backgroundColor('#F5F3FF')
            .fontColor('#6D28D9')
            .enabled(!this.isBusy)
            .onClick(() => this.onSyncCloudAlbums())
        }
        .width('100%')
        .padding(16)
        .backgroundColor(Color.White)
        .borderRadius(16)
        .alignItems(HorizontalAlign.Start)

        // Failed items summary card
        if (this.progress.failedItems.length > 0) {
          Column({ space: 8 }) {
            Text(`失败/跳过明细（${this.progress.failedItems.length} 项）`)
              .fontSize(15)
              .fontWeight(FontWeight.Bold)
              .fontColor('#B91C1C')
            ForEach(this.progress.failedItems.slice(0, 30), (fi: FailedSyncItem, idx: number) => {
              Column({ space: 2 }) {
                Text(`[${fi.direction}] ${fi.filename}`)
                  .fontSize(13)
                  .fontWeight(FontWeight.Medium)
                  .fontColor('#7F1D1D')
                Text(fi.error)
                  .fontSize(12)
                  .fontColor('#991B1B')
              }
              .width('100%')
              .padding(8)
              .backgroundColor('#FEF2F2')
              .borderRadius(8)
              .alignItems(HorizontalAlign.Start)
            }, (fi: FailedSyncItem, idx: number) => `${idx}_${fi.filename}`)
          }
          .width('100%')
          .padding(16)
          .backgroundColor(Color.White)
          .borderRadius(16)
          .alignItems(HorizontalAlign.Start)
        }
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 12, bottom: 24 })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
    .scrollBar(BarState.Off)
  }
}
