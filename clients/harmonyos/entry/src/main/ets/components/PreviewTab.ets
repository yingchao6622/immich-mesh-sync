import { image } from '@kit.ImageKit';
import {
  albumKeyOf,
  DeletedCandidateDto,
  LocalAlbumSummary,
  LocalMediaItem,
  PendingLocalCleanupDto,
  PullAlbumSummaryDto,
  PullAssetItemDto,
  PullBatchResponse,
  SyncOptions,
  SyncPlan,
  SyncSettings
} from '../models/SyncModels';
import { CoordinatorApi } from '../services/CoordinatorApi';
import { GalleryRepository } from '../services/GalleryRepository';
import { ThumbnailCache } from '../services/ThumbnailCache';
import { formatBytes, formatTimestamp, resolveDisplayAlbumName } from '../utils/Formatters';

@Component
struct DirectionChip {
  @Prop label: string = '';
  @Prop active: boolean = false;
  onToggle: () => void = () => {};

  build() {
    Text(this.active ? `✓ ${this.label}` : this.label)
      .fontSize(12)
      .fontWeight(FontWeight.Medium)
      .fontColor(this.active ? Color.White : '#475569')
      .padding({ left: 12, right: 12, top: 6, bottom: 6 })
      .backgroundColor(this.active ? '#2563EB' : '#E2E8F0')
      .borderRadius(99)
      .onClick(() => this.onToggle())
  }
}

@Component
struct RemoteThumbTile {
  @Prop @Watch('onAssetChange') assetId: string = '';
  @Prop sizeMode: string = 'thumbnail';
  @Prop cornerRadius: number = 0;
  @Prop showVideoBadge: boolean = false;
  @Prop showLiveBadge: boolean = false;
  thumbCache: ThumbnailCache | null = null;

  @State pixelMap: image.PixelMap | null = null;
  @State loadedKey: string = '';
  private destroyed: boolean = false;

  aboutToAppear(): void {
    this.destroyed = false;
    this.loadImage();
  }

  aboutToDisappear(): void {
    this.destroyed = true;
    this.pixelMap = null;
  }

  onAssetChange(): void {
    this.loadImage();
  }

  private async loadImage(): Promise<void> {
    if (this.thumbCache === null || this.assetId.length === 0) {
      return;
    }
    const targetKey: string = `${this.assetId}:${this.sizeMode}`;
    if (this.loadedKey === targetKey) {
      return;
    }
    try {
      const pm: image.PixelMap | null = await this.thumbCache.getRemoteThumbnail(this.assetId, this.sizeMode);
      if (!this.destroyed && pm !== null) {
        this.pixelMap = pm;
        this.loadedKey = targetKey;
      }
    } catch (_) {
      // ignore thumbnail load failure
    }
  }

  build() {
    Stack({ alignContent: Alignment.BottomEnd }) {
      if (this.pixelMap !== null) {
        Image(this.pixelMap)
          .width('100%')
          .height('100%')
          .objectFit(ImageFit.Cover)
          .borderRadius(this.cornerRadius)
      } else {
        Column() {
          Text('🖼')
            .fontSize(20)
            .opacity(0.4)
        }
        .width('100%')
        .height('100%')
        .backgroundColor('#E2E8F0')
        .borderRadius(this.cornerRadius)
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
      }

      if (this.showVideoBadge) {
        Text('▶ 视频')
          .fontSize(10)
          .fontColor(Color.White)
          .padding({ left: 6, right: 6, top: 2, bottom: 2 })
          .backgroundColor('#99000000')
          .borderRadius(6)
          .margin(6)
      } else if (this.showLiveBadge) {
        Text('◉ 实况')
          .fontSize(10)
          .fontColor(Color.White)
          .padding({ left: 6, right: 6, top: 2, bottom: 2 })
          .backgroundColor('#99000000')
          .borderRadius(6)
          .margin(6)
      }
    }
    .width('100%')
    .height('100%')
  }
}

@Component
struct LocalThumbTile {
  item: LocalMediaItem | null = null;
  gallery: GalleryRepository | null = null;
  @Prop cornerRadius: number = 0;

  @State pixelMap: image.PixelMap | null = null;
  private destroyed: boolean = false;

  aboutToAppear(): void {
    this.destroyed = false;
    this.loadLocal();
  }

  aboutToDisappear(): void {
    this.destroyed = true;
    // Detach reference safely; let ArkTS GC collect PixelMap after UI render frame completes
    this.pixelMap = null;
  }

  private async loadLocal(): Promise<void> {
    if (this.item === null || this.gallery === null) {
      return;
    }
    try {
      const pm: image.PixelMap | null = await this.gallery.loadLocalThumbnail(this.item.photoAsset, 256);
      if (!this.destroyed && pm !== null) {
        this.pixelMap = pm;
      }
    } catch (_) {
      // ignore local thumbnail load failure
    }
  }

  build() {
    Stack({ alignContent: Alignment.BottomEnd }) {
      if (this.pixelMap !== null) {
        Image(this.pixelMap)
          .width('100%')
          .height('100%')
          .objectFit(ImageFit.Cover)
          .borderRadius(this.cornerRadius)
      } else {
        Column() {
          Text('📷')
            .fontSize(20)
            .opacity(0.4)
        }
        .width('100%')
        .height('100%')
        .backgroundColor('#E2E8F0')
        .borderRadius(this.cornerRadius)
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
      }

      if (this.item !== null && this.item.mediaType === 'VIDEO') {
        Text('▶ 视频')
          .fontSize(10)
          .fontColor(Color.White)
          .padding({ left: 6, right: 6, top: 2, bottom: 2 })
          .backgroundColor('#99000000')
          .borderRadius(6)
          .margin(6)
      } else if (this.item !== null && this.item.isMovingPhoto) {
        Text('◉ 实况')
          .fontSize(10)
          .fontColor(Color.White)
          .padding({ left: 6, right: 6, top: 2, bottom: 2 })
          .backgroundColor('#99000000')
          .borderRadius(6)
          .margin(6)
      }
    }
    .width('100%')
    .height('100%')
  }
}

@Component
struct CloudAlbumCard {
  @Prop coverAssetId: string = '';
  @Prop title: string = '';
  @Prop subtitle: string = '';
  @Prop selected: boolean = true;
  thumbCache: ThumbnailCache | null = null;

  onToggleSelect: () => void = () => {};
  onOpenAlbum: () => void = () => {};

  build() {
    Column() {
      Stack({ alignContent: Alignment.TopEnd }) {
        RemoteThumbTile({
          assetId: this.coverAssetId,
          sizeMode: 'thumbnail',
          cornerRadius: 12,
          showVideoBadge: false,
          thumbCache: this.thumbCache
        })
          .width('100%')
          .height(132)

        // Custom crisp circular checkmark badge (reliable reactive state, zero Checkbox loop!)
        Row() {
          Text(this.selected ? '✓' : '')
            .fontSize(14)
            .fontWeight(FontWeight.Bold)
            .fontColor(Color.White)
        }
        .width(26)
        .height(26)
        .margin(8)
        .borderRadius(13)
        .backgroundColor(this.selected ? '#2563EB' : '#66000000')
        .border({ width: 1.5, color: Color.White })
        .justifyContent(FlexAlign.Center)
        .alignItems(VerticalAlign.Center)
        .onClick(() => this.onToggleSelect())
      }
      .width('100%')

      Column({ space: 2 }) {
        Text(this.title)
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#0F172A')
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
        Text(this.subtitle)
          .fontSize(12)
          .fontColor('#64748B')
      }
      .width('100%')
      .padding({ left: 8, right: 8, top: 8, bottom: 10 })
      .alignItems(HorizontalAlign.Start)
    }
    .width('100%')
    .backgroundColor(Color.White)
    .borderRadius(14)
    .clip(true)
    .onClick(() => this.onOpenAlbum())
  }
}

@Component
struct LocalAlbumCard {
  coverItem: LocalMediaItem | null = null;
  gallery: GalleryRepository | null = null;
  @Prop title: string = '';
  @Prop subtitle: string = '';
  @Prop selected: boolean = true;

  onToggleSelect: () => void = () => {};
  onOpenAlbum: () => void = () => {};

  build() {
    Column() {
      Stack({ alignContent: Alignment.TopEnd }) {
        LocalThumbTile({
          item: this.coverItem,
          gallery: this.gallery,
          cornerRadius: 12
        })
          .width('100%')
          .height(120)

        Row() {
          Text(this.selected ? '✓' : '')
            .fontSize(14)
            .fontWeight(FontWeight.Bold)
            .fontColor(Color.White)
        }
        .width(26)
        .height(26)
        .margin({ top: 8, right: 8 })
        .borderRadius(13)
        .backgroundColor(this.selected ? '#2563EB' : '#66000000')
        .border({ width: 1.5, color: Color.White })
        .justifyContent(FlexAlign.Center)
        .alignItems(VerticalAlign.Center)
        .onClick(() => this.onToggleSelect())
      }
      .width('100%')
      .height(120)

      Column({ space: 2 }) {
        Text(this.title)
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#0F172A')
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
        Text(this.subtitle)
          .fontSize(12)
          .fontColor('#64748B')
      }
      .width('100%')
      .padding({ left: 8, right: 8, top: 8, bottom: 10 })
      .alignItems(HorizontalAlign.Start)
    }
    .width('100%')
    .backgroundColor(Color.White)
    .borderRadius(14)
    .clip(true)
    .opacity(this.selected ? 1.0 : 0.55)
    .onClick(() => this.onOpenAlbum())
  }
}

@Component
export struct PreviewTab {
  @Link @Watch('onPlanChange') plan: SyncPlan | null;
  @Link settings: SyncSettings;
  @Link options: SyncOptions;
  @Prop isBusy: boolean = false;
  thumbCache: ThumbnailCache | null = null;
  gallery: GalleryRepository | null = null;

  onOptionsChange: (next: SyncOptions) => void = () => {};
  onRescan: () => void = () => {};
  onStartSync: () => void = () => {};
  onCleanPendingLocal: (localIds: string[]) => void = () => {};

  // Drill-down navigation state
  @State openedCloudAlbum: PullAlbumSummaryDto | null = null;
  @State openedLocalAlbum: LocalAlbumSummary | null = null;
  @State openedDeletedList: boolean = false;
  @State openedCleanupList: boolean = false;
  @State localVisibleCount: number = 30;
  @State deletedVisibleCount: number = 30;
  @State cleanupVisibleCount: number = 30;
  @State cleanupSelectedIds: string[] = [];

  // Paginated cloud album items (order=DESC)
  @State cloudItems: PullAssetItemDto[] = [];
  @State cloudHasMore: boolean = false;
  @State cloudLoading: boolean = false;
  @State cloudCursorTakenAt: number | null = null;
  @State cloudCursorAssetId: string | null = null;
  @State cloudError: string = '';

  // Full-screen lightbox state
  @State lightboxRemote: PullAssetItemDto | null = null;
  @State lightboxLocal: LocalMediaItem | null = null;
  @State lightboxDeleted: DeletedCandidateDto | null = null;
  @State lightboxCleanup: PendingLocalCleanupDto | null = null;
  @State lightboxPixelMap: image.PixelMap | null = null;

  onPlanChange(): void {
    if (this.plan === null) {
      this.openedCloudAlbum = null;
      this.openedLocalAlbum = null;
      this.openedDeletedList = false;
      this.openedCleanupList = false;
      this.cleanupSelectedIds = [];
      return;
    }
    if (this.openedCleanupList) {
      const remaining: PendingLocalCleanupDto[] = this.plan.manifest.pending_local_cleanup;
      if (remaining.length === 0) {
        this.openedCleanupList = false;
        this.cleanupSelectedIds = [];
      } else {
        const validSet: Set<string> = new Set<string>();
        for (let i: number = 0; i < remaining.length; i++) {
          validSet.add(remaining[i].local_id);
        }
        const pruned: string[] = [];
        for (let i: number = 0; i < this.cleanupSelectedIds.length; i++) {
          if (validSet.has(this.cleanupSelectedIds[i])) {
            pruned.push(this.cleanupSelectedIds[i]);
          }
        }
        this.cleanupSelectedIds = pruned;
      }
    }
  }

  private getEffectiveSelectedKeys(): Set<string> {
    const res: Set<string> = new Set<string>();
    if (this.plan === null) {
      return res;
    }
    if (this.options.selectedPullAlbumKeys !== null) {
      for (let i: number = 0; i < this.options.selectedPullAlbumKeys.length; i++) {
        res.add(this.options.selectedPullAlbumKeys[i]);
      }
      return res;
    }
    const albums: PullAlbumSummaryDto[] = this.plan.manifest.pull_summary.albums;
    for (let i: number = 0; i < albums.length; i++) {
      res.add(albumKeyOf(albums[i].album_name));
    }
    return res;
  }

  private isAlbumSelected(albumName: string | null): boolean {
    if (!this.options.enablePull) {
      return false;
    }
    const selected: Set<string> = this.getEffectiveSelectedKeys();
    return selected.has(albumKeyOf(albumName));
  }

  private toggleCloudAlbumSelection(albumName: string | null): void {
    const key: string = albumKeyOf(albumName);
    const nextOpt: SyncOptions = this.options.clone();
    if (!this.options.enablePull) {
      nextOpt.enablePull = true;
      nextOpt.selectedPullAlbumKeys = [key];
      this.onOptionsChange(nextOpt);
      return;
    }
    const selected: Set<string> = this.getEffectiveSelectedKeys();
    if (selected.has(key)) {
      selected.delete(key);
    } else {
      selected.add(key);
    }
    const nextList: string[] = [];
    selected.forEach((k: string) => nextList.push(k));
    nextOpt.selectedPullAlbumKeys = nextList;
    if (nextList.length > 0) {
      nextOpt.enablePull = true;
    }
    this.onOptionsChange(nextOpt);
  }

  private selectAllCloudAlbums(): void {
    if (this.plan === null) {
      return;
    }
    const nextOpt: SyncOptions = this.options.clone();
    nextOpt.selectedPullAlbumKeys = null;
    nextOpt.enablePull = true;
    this.onOptionsChange(nextOpt);
  }

  private clearAllCloudAlbums(): void {
    const nextOpt: SyncOptions = this.options.clone();
    nextOpt.selectedPullAlbumKeys = [];
    this.onOptionsChange(nextOpt);
  }

  private getEffectiveSelectedUploadKeys(): Set<string> {
    const res: Set<string> = new Set<string>();
    if (this.plan === null) {
      return res;
    }
    if (this.options.selectedUploadAlbumKeys !== null) {
      for (let i: number = 0; i < this.options.selectedUploadAlbumKeys.length; i++) {
        res.add(this.options.selectedUploadAlbumKeys[i]);
      }
      return res;
    }
    const albums: LocalAlbumSummary[] = this.plan.uploadAlbums;
    for (let i: number = 0; i < albums.length; i++) {
      res.add(albumKeyOf(albums[i].albumName));
    }
    return res;
  }

  private isUploadAlbumSelected(albumName: string | null): boolean {
    if (!this.options.enableUpload) {
      return false;
    }
    return this.getEffectiveSelectedUploadKeys().has(albumKeyOf(albumName));
  }

  private toggleUploadAlbumSelection(albumName: string | null): void {
    const key: string = albumKeyOf(albumName);
    const nextOpt: SyncOptions = this.options.clone();
    if (!this.options.enableUpload) {
      nextOpt.enableUpload = true;
      nextOpt.selectedUploadAlbumKeys = [key];
      this.onOptionsChange(nextOpt);
      return;
    }
    const selected: Set<string> = this.getEffectiveSelectedUploadKeys();
    if (selected.has(key)) {
      selected.delete(key);
    } else {
      selected.add(key);
    }
    const nextList: string[] = [];
    selected.forEach((k: string) => nextList.push(k));
    nextOpt.selectedUploadAlbumKeys = nextList;
    if (nextList.length > 0) {
      nextOpt.enableUpload = true;
    }
    this.onOptionsChange(nextOpt);
  }

  private selectAllUploadAlbums(): void {
    const nextOpt: SyncOptions = this.options.clone();
    nextOpt.selectedUploadAlbumKeys = null;
    nextOpt.enableUpload = true;
    this.onOptionsChange(nextOpt);
  }

  private clearAllUploadAlbums(): void {
    const nextOpt: SyncOptions = this.options.clone();
    nextOpt.selectedUploadAlbumKeys = [];
    this.onOptionsChange(nextOpt);
  }

  private selectedUploadItemCount(): number {
    if (this.plan === null || !this.options.enableUpload) {
      return 0;
    }
    const selected: Set<string> = this.getEffectiveSelectedUploadKeys();
    let count: number = 0;
    for (let i: number = 0; i < this.plan.uploadAlbums.length; i++) {
      if (selected.has(albumKeyOf(this.plan.uploadAlbums[i].albumName))) {
        count += this.plan.uploadAlbums[i].count;
      }
    }
    return count;
  }

  private openCloudAlbum(album: PullAlbumSummaryDto): void {
    this.openedLocalAlbum = null;
    this.openedDeletedList = false;
    this.openedCleanupList = false;
    this.openedCloudAlbum = album;
    this.cloudItems = [];
    this.cloudHasMore = true;
    this.cloudCursorTakenAt = null;
    this.cloudCursorAssetId = null;
    this.cloudError = '';
    this.loadNextCloudPage();
  }

  private openLocalAlbum(album: LocalAlbumSummary): void {
    this.openedCloudAlbum = null;
    this.openedDeletedList = false;
    this.openedCleanupList = false;
    this.localVisibleCount = 30;
    this.openedLocalAlbum = album;
  }

  private openDeletedListView(): void {
    this.openedCloudAlbum = null;
    this.openedLocalAlbum = null;
    this.openedCleanupList = false;
    this.deletedVisibleCount = 30;
    this.openedDeletedList = true;
  }

  private openCleanupListView(): void {
    this.openedCloudAlbum = null;
    this.openedLocalAlbum = null;
    this.openedDeletedList = false;
    this.cleanupVisibleCount = 30;
    this.cleanupSelectedIds = this.allCleanupLocalIds();
    this.openedCleanupList = true;
  }

  private allCleanupLocalIds(): string[] {
    if (this.plan === null) {
      return [];
    }
    const items: PendingLocalCleanupDto[] = this.plan.manifest.pending_local_cleanup;
    const ids: string[] = [];
    for (let i: number = 0; i < items.length; i++) {
      ids.push(items[i].local_id);
    }
    return ids;
  }

  private isCleanupItemSelected(localId: string): boolean {
    return this.cleanupSelectedIds.indexOf(localId) >= 0;
  }

  private toggleCleanupItemSelection(localId: string): void {
    const next: string[] = [];
    let found: boolean = false;
    for (let i: number = 0; i < this.cleanupSelectedIds.length; i++) {
      if (this.cleanupSelectedIds[i] === localId) {
        found = true;
      } else {
        next.push(this.cleanupSelectedIds[i]);
      }
    }
    if (!found) {
      next.push(localId);
    }
    this.cleanupSelectedIds = next;
  }

  private selectAllCleanupItems(): void {
    this.cleanupSelectedIds = this.allCleanupLocalIds();
  }

  private clearAllCleanupItems(): void {
    this.cleanupSelectedIds = [];
  }

  private effectiveSelectedCleanupIds(): string[] {
    if (this.plan === null) {
      return [];
    }
    const validSet: Set<string> = new Set<string>();
    const items: PendingLocalCleanupDto[] = this.plan.manifest.pending_local_cleanup;
    for (let i: number = 0; i < items.length; i++) {
      validSet.add(items[i].local_id);
    }
    const res: string[] = [];
    for (let i: number = 0; i < this.cleanupSelectedIds.length; i++) {
      if (validSet.has(this.cleanupSelectedIds[i])) {
        res.push(this.cleanupSelectedIds[i]);
      }
    }
    return res;
  }

  private findLocalForCleanup(localId: string): LocalMediaItem | null {
    if (this.plan === null) {
      return null;
    }
    const found: LocalMediaItem | undefined = this.plan.localById.get(localId);
    return found !== undefined ? found : null;
  }

  private visibleCleanupItems(maxCount: number): PendingLocalCleanupDto[] {
    if (this.plan === null) {
      return [];
    }
    const all: PendingLocalCleanupDto[] = this.plan.manifest.pending_local_cleanup;
    if (all.length <= maxCount) {
      return all;
    }
    return all.slice(0, maxCount);
  }

  private async loadNextCloudPage(): Promise<void> {
    if (this.openedCloudAlbum === null || this.cloudLoading || !this.cloudHasMore) {
      return;
    }
    const targetAlbumName: string | null = this.openedCloudAlbum.album_name;
    this.cloudLoading = true;
    this.cloudError = '';
    try {
      const api: CoordinatorApi = new CoordinatorApi(this.settings.serverUrl, this.settings.syncToken);
      const resp: PullBatchResponse = await api.pullBatch(
        this.settings.deviceId.trim(),
        30,
        this.cloudCursorTakenAt,
        this.cloudCursorAssetId,
        [targetAlbumName],
        'DESC'
      );
      if (this.openedCloudAlbum === null || this.openedCloudAlbum.album_name !== targetAlbumName) {
        return;
      }
      const merged: PullAssetItemDto[] = this.cloudItems.slice();
      for (let i: number = 0; i < resp.items.length; i++) {
        merged.push(resp.items[i]);
      }
      this.cloudItems = merged;
      this.cloudCursorTakenAt = resp.next_cursor_taken_at;
      this.cloudCursorAssetId = resp.next_cursor_asset_id;
      this.cloudHasMore = resp.has_more && resp.items.length > 0;
    } catch (err) {
      this.cloudError = err instanceof Error ? err.message : String(err);
    } finally {
      this.cloudLoading = false;
    }
  }

  private async openRemoteLightbox(item: PullAssetItemDto): Promise<void> {
    try {
      this.lightboxLocal = null;
      this.lightboxDeleted = null;
      this.lightboxCleanup = null;
      this.lightboxRemote = item;
      this.lightboxPixelMap = null;
      if (this.thumbCache !== null) {
        const pm: image.PixelMap | null = await this.thumbCache.getRemoteThumbnail(item.immich_asset_id, 'preview');
        if (this.lightboxRemote !== null && this.lightboxRemote.immich_asset_id === item.immich_asset_id) {
          this.lightboxPixelMap = pm;
        }
      }
    } catch (_) {
      // ignore
    }
  }

  private async openLocalLightbox(item: LocalMediaItem): Promise<void> {
    try {
      this.lightboxRemote = null;
      this.lightboxDeleted = null;
      this.lightboxCleanup = null;
      this.lightboxLocal = item;
      this.lightboxPixelMap = null;
      if (this.gallery !== null) {
        const pm: image.PixelMap | null = await this.gallery.loadLocalThumbnail(item.photoAsset, 1080);
        if (this.lightboxLocal !== null && this.lightboxLocal.localId === item.localId) {
          this.lightboxPixelMap = pm;
        }
      }
    } catch (_) {
      // ignore
    }
  }

  private async openDeletedLightbox(item: DeletedCandidateDto): Promise<void> {
    try {
      this.lightboxRemote = null;
      this.lightboxLocal = null;
      this.lightboxCleanup = null;
      this.lightboxDeleted = item;
      this.lightboxPixelMap = null;
      if (this.thumbCache !== null) {
        const pm: image.PixelMap | null = await this.thumbCache.getRemoteThumbnail(item.immich_asset_id, 'preview');
        if (this.lightboxDeleted !== null && this.lightboxDeleted.immich_asset_id === item.immich_asset_id) {
          this.lightboxPixelMap = pm;
        }
      }
    } catch (_) {
      // ignore
    }
  }

  private async openCleanupLightbox(item: PendingLocalCleanupDto): Promise<void> {
    try {
      this.lightboxRemote = null;
      this.lightboxLocal = null;
      this.lightboxDeleted = null;
      this.lightboxCleanup = item;
      this.lightboxPixelMap = null;
      let pm: image.PixelMap | null = null;
      const localItem: LocalMediaItem | null = this.findLocalForCleanup(item.local_id);
      if (localItem !== null && this.gallery !== null) {
        pm = await this.gallery.loadLocalThumbnail(localItem.photoAsset, 1080);
      }
      if (pm === null && this.thumbCache !== null) {
        pm = await this.thumbCache.getRemoteThumbnail(item.immich_asset_id, 'preview');
      }
      if (this.lightboxCleanup !== null && this.lightboxCleanup.local_id === item.local_id) {
        this.lightboxPixelMap = pm;
      }
    } catch (_) {
      // ignore
    }
  }

  private closeLightbox(): void {
    this.lightboxRemote = null;
    this.lightboxLocal = null;
    this.lightboxDeleted = null;
    this.lightboxCleanup = null;
    this.lightboxPixelMap = null;
  }

  private selectedPullSummaryText(): string {
    if (this.plan === null) {
      return '';
    }
    if (!this.options.enablePull) {
      return '拉取已关闭';
    }
    const albums: PullAlbumSummaryDto[] = this.plan.manifest.pull_summary.albums;
    const selected: Set<string> = this.getEffectiveSelectedKeys();
    let count: number = 0;
    let bytes: number = 0;
    for (let i: number = 0; i < albums.length; i++) {
      if (selected.has(albumKeyOf(albums[i].album_name))) {
        count += albums[i].missing_count;
        bytes += albums[i].missing_bytes;
      }
    }
    return `拉取 ${count} 项 (${formatBytes(bytes)})`;
  }

  private visibleLocalItems(): LocalMediaItem[] {
    if (this.openedLocalAlbum === null) {
      return [];
    }
    const all: LocalMediaItem[] = this.openedLocalAlbum.items;
    if (all.length <= this.localVisibleCount) {
      return all;
    }
    return all.slice(0, this.localVisibleCount);
  }

  private visibleDeletedItems(maxCount: number): DeletedCandidateDto[] {
    if (this.plan === null) {
      return [];
    }
    const all: DeletedCandidateDto[] = this.plan.manifest.deleted_candidates;
    if (all.length <= maxCount) {
      return all;
    }
    return all.slice(0, maxCount);
  }

  @Builder
  LightboxOverlay() {
    Column() {
      Row() {
        Text(
          this.lightboxRemote !== null
            ? this.lightboxRemote.original_filename
            : (this.lightboxLocal !== null
              ? this.lightboxLocal.displayName
              : (this.lightboxDeleted !== null
                ? this.lightboxDeleted.original_filename
                : (this.lightboxCleanup !== null ? this.lightboxCleanup.original_filename : '')))
        )
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor(Color.White)
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
          .layoutWeight(1)

        Button('关闭')
          .height(32)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#33FFFFFF')
          .fontColor(Color.White)
          .onClick(() => this.closeLightbox())
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 16, bottom: 12 })

      Stack() {
        if (this.lightboxPixelMap !== null) {
          Image(this.lightboxPixelMap)
            .width('100%')
            .height('100%')
            .objectFit(ImageFit.Contain)
        } else {
          LoadingProgress()
            .width(42)
            .height(42)
            .color(Color.White)
        }
      }
      .width('100%')
      .layoutWeight(1)
      .padding(8)

      Column({ space: 4 }) {
        if (this.lightboxRemote !== null) {
          Text(
            `拍摄时间：${formatTimestamp(this.lightboxRemote.canonical_taken_at)} · ` +
            `${formatBytes(this.lightboxRemote.file_size)}`
          )
            .fontSize(12)
            .fontColor('#E2E8F0')
          Text(
            `云端相册：${resolveDisplayAlbumName(this.lightboxRemote.album_name, this.settings.defaultUnassignedAlbum)} · ` +
            `EXIF：${this.lightboxRemote.exif_status}`
          )
            .fontSize(12)
            .fontColor('#94A3B8')
        } else if (this.lightboxLocal !== null) {
          Text(
            `拍摄时间：${formatTimestamp(this.lightboxLocal.takenAtSeconds)} · ` +
            `${formatBytes(this.lightboxLocal.fileSize)}`
          )
            .fontSize(12)
            .fontColor('#E2E8F0')
          Text(`本地相册：${resolveDisplayAlbumName(this.lightboxLocal.albumName, '未分类')}`)
            .fontSize(12)
            .fontColor('#94A3B8')
        } else if (this.lightboxDeleted !== null) {
          Text(`拍摄时间：${formatTimestamp(this.lightboxDeleted.canonical_taken_at)}`)
            .fontSize(12)
            .fontColor('#E2E8F0')
          Text('状态：本机已删除 · 确认同步后将移入 Immich 留存相册（不会永久删除原图）')
            .fontSize(12)
            .fontColor('#FCD34D')
        } else if (this.lightboxCleanup !== null) {
          if (this.findLocalForCleanup(this.lightboxCleanup.local_id) !== null) {
            Text(
              `本机文件：${formatTimestamp(this.findLocalForCleanup(this.lightboxCleanup.local_id)?.takenAtSeconds || 0)} · ` +
              `${formatBytes(this.findLocalForCleanup(this.lightboxCleanup.local_id)?.fileSize || 0)}`
            )
              .fontSize(12)
              .fontColor('#E2E8F0')
          }
          Text('状态：已在其他设备删除并移入云端留存区 · 常规同步不会自动删本机，可手动按需清理本机副本')
            .fontSize(12)
            .fontColor('#FDA4AF')
        }
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 10, bottom: 20 })
      .alignItems(HorizontalAlign.Start)
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#E6000000')
  }

  @Builder
  CloudAlbumDetailView() {
    Column() {
      Row({ space: 10 }) {
        Button('‹ 返回')
          .height(34)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#E2E8F0')
          .fontColor('#0F172A')
          .onClick(() => {
            this.openedCloudAlbum = null;
            this.cloudItems = [];
          })

        Column({ space: 2 }) {
          Text(resolveDisplayAlbumName(this.openedCloudAlbum?.album_name, this.settings.defaultUnassignedAlbum))
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
          Text(
            `${this.openedCloudAlbum?.missing_count || 0} 项 · ` +
            `${formatBytes(this.openedCloudAlbum?.missing_bytes || 0)}`
          )
            .fontSize(12)
            .fontColor('#64748B')
        }
        .layoutWeight(1)
        .alignItems(HorizontalAlign.Start)

        DirectionChip({
          label: this.isAlbumSelected(this.openedCloudAlbum?.album_name || null) ? '已勾选' : '未勾选',
          active: this.isAlbumSelected(this.openedCloudAlbum?.album_name || null),
          onToggle: () => {
            if (this.openedCloudAlbum !== null) {
              this.toggleCloudAlbumSelection(this.openedCloudAlbum.album_name);
            }
          }
        })
      }
      .width('100%')
      .padding({ left: 12, right: 16, top: 10, bottom: 10 })
      .backgroundColor(Color.White)

      if (this.cloudError.length > 0) {
        Text(`加载失败：${this.cloudError}`)
          .fontSize(13)
          .fontColor('#DC2626')
          .padding(12)
      }

      Grid() {
        ForEach(this.cloudItems, (item: PullAssetItemDto) => {
          GridItem() {
            RemoteThumbTile({
              assetId: item.immich_asset_id,
              sizeMode: 'thumbnail',
              cornerRadius: 4,
              showVideoBadge: item.media_type.toUpperCase() === 'VIDEO',
              showLiveBadge: item.media_type.toUpperCase() !== 'VIDEO' &&
                item.live_photo_video_id !== null &&
                item.live_photo_video_id !== undefined &&
                item.live_photo_video_id.length > 0,
              thumbCache: this.thumbCache
            })
              .width('100%')
              .aspectRatio(1)
              .onClick(() => this.openRemoteLightbox(item))
          }
        }, (item: PullAssetItemDto) => item.immich_asset_id)
      }
      .columnsTemplate('1fr 1fr 1fr')
      .columnsGap(3)
      .rowsGap(3)
      .width('100%')
      .layoutWeight(1)
      .padding(4)
      .onReachEnd(() => {
        this.loadNextCloudPage();
      })

      if (this.cloudLoading) {
        Row({ space: 8 }) {
          LoadingProgress().width(20).height(20).color('#2563EB')
          Text('加载更多照片...').fontSize(12).fontColor('#64748B')
        }
        .padding(8)
      }
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }

  @Builder
  LocalAlbumDetailView() {
    Column() {
      Row({ space: 10 }) {
        Button('‹ 返回')
          .height(34)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#E2E8F0')
          .fontColor('#0F172A')
          .onClick(() => {
            this.openedLocalAlbum = null;
          })

        Column({ space: 2 }) {
          Text(resolveDisplayAlbumName(this.openedLocalAlbum?.albumName, '本机相册'))
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
            .maxLines(1)
          Text(
            `待查重/上传 ${this.openedLocalAlbum?.count || 0} 项 · ` +
            `${formatBytes(this.openedLocalAlbum?.totalBytes || 0)}`
          )
            .fontSize(12)
            .fontColor('#64748B')
        }
        .layoutWeight(1)
        .alignItems(HorizontalAlign.Start)

        DirectionChip({
          label: this.isUploadAlbumSelected(this.openedLocalAlbum?.albumName || null) ? '已勾选' : '未勾选',
          active: this.isUploadAlbumSelected(this.openedLocalAlbum?.albumName || null),
          onToggle: () => {
            if (this.openedLocalAlbum !== null) {
              this.toggleUploadAlbumSelection(this.openedLocalAlbum.albumName);
            }
          }
        })
      }
      .width('100%')
      .padding({ left: 12, right: 16, top: 10, bottom: 10 })
      .backgroundColor(Color.White)

      Grid() {
        ForEach(this.visibleLocalItems(), (item: LocalMediaItem) => {
          GridItem() {
            LocalThumbTile({
              item: item,
              gallery: this.gallery,
              cornerRadius: 4
            })
              .width('100%')
              .aspectRatio(1)
              .onClick(() => this.openLocalLightbox(item))
          }
        }, (item: LocalMediaItem) => item.localId)
      }
      .columnsTemplate('1fr 1fr 1fr')
      .columnsGap(3)
      .rowsGap(3)
      .width('100%')
      .layoutWeight(1)
      .padding(4)
      .onReachEnd(() => {
        if (this.openedLocalAlbum !== null && this.localVisibleCount < this.openedLocalAlbum.items.length) {
          this.localVisibleCount += 30;
        }
      })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }

  @Builder
  DeletedDetailView() {
    Column() {
      Row({ space: 10 }) {
        Button('‹ 返回')
          .height(34)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#E2E8F0')
          .fontColor('#0F172A')
          .onClick(() => {
            this.openedDeletedList = false;
          })

        Column({ space: 2 }) {
          Text('本机已删 · 待移入留存相册')
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
            .maxLines(1)
          Text(`共 ${this.plan ? this.plan.manifest.deleted_candidates.length : 0} 项 · 仅归档不永久删除`)
            .fontSize(12)
            .fontColor('#B45309')
        }
        .layoutWeight(1)
        .alignItems(HorizontalAlign.Start)
      }
      .width('100%')
      .padding({ left: 12, right: 16, top: 10, bottom: 10 })
      .backgroundColor(Color.White)

      Grid() {
        ForEach(this.visibleDeletedItems(this.deletedVisibleCount), (item: DeletedCandidateDto) => {
          GridItem() {
            RemoteThumbTile({
              assetId: item.immich_asset_id,
              sizeMode: 'thumbnail',
              cornerRadius: 4,
              showVideoBadge: false,
              thumbCache: this.thumbCache
            })
              .width('100%')
              .aspectRatio(1)
              .onClick(() => this.openDeletedLightbox(item))
          }
        }, (item: DeletedCandidateDto) => `del_${item.local_id}_${item.immich_asset_id}`)
      }
      .columnsTemplate('1fr 1fr 1fr')
      .columnsGap(3)
      .rowsGap(3)
      .width('100%')
      .layoutWeight(1)
      .padding(4)
      .onReachEnd(() => {
        if (this.plan !== null && this.deletedVisibleCount < this.plan.manifest.deleted_candidates.length) {
          this.deletedVisibleCount += 30;
        }
      })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }

  @Builder
  PendingCleanupDetailView() {
    Column() {
      Row({ space: 8 }) {
        Button('‹ 返回')
          .height(34)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#E2E8F0')
          .fontColor('#0F172A')
          .onClick(() => {
            this.openedCleanupList = false;
          })

        Column({ space: 2 }) {
          Text('其他设备已删 · 本机待清理')
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#9F1239')
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
          Text(
            `已选 ${this.effectiveSelectedCleanupIds().length} / ` +
            `${this.plan ? this.plan.manifest.pending_local_cleanup.length : 0} 项 · 仅删本机副本`
          )
            .fontSize(12)
            .fontColor('#BE123C')
        }
        .layoutWeight(1)
        .alignItems(HorizontalAlign.Start)

        Text('全选')
          .fontSize(13)
          .fontColor('#2563EB')
          .onClick(() => this.selectAllCleanupItems())
        Text('清空')
          .fontSize(13)
          .fontColor('#64748B')
          .onClick(() => this.clearAllCleanupItems())
      }
      .width('100%')
      .padding({ left: 12, right: 14, top: 10, bottom: 10 })
      .backgroundColor(Color.White)

      Grid() {
        ForEach(this.visibleCleanupItems(this.cleanupVisibleCount), (item: PendingLocalCleanupDto) => {
          GridItem() {
            Stack({ alignContent: Alignment.TopEnd }) {
              if (this.findLocalForCleanup(item.local_id) !== null) {
                LocalThumbTile({
                  item: this.findLocalForCleanup(item.local_id),
                  gallery: this.gallery,
                  cornerRadius: 4
                })
                  .width('100%')
                  .height('100%')
                  .onClick(() => this.openCleanupLightbox(item))
              } else {
                RemoteThumbTile({
                  assetId: item.immich_asset_id,
                  sizeMode: 'thumbnail',
                  cornerRadius: 4,
                  showVideoBadge: false,
                  thumbCache: this.thumbCache
                })
                  .width('100%')
                  .height('100%')
                  .onClick(() => this.openCleanupLightbox(item))
              }

              Row() {
                Text(this.isCleanupItemSelected(item.local_id) ? '✓' : '')
                  .fontSize(13)
                  .fontWeight(FontWeight.Bold)
                  .fontColor(Color.White)
              }
              .width(24)
              .height(24)
              .margin(6)
              .borderRadius(12)
              .backgroundColor(this.isCleanupItemSelected(item.local_id) ? '#E11D48' : '#66000000')
              .border({ width: 1.5, color: Color.White })
              .justifyContent(FlexAlign.Center)
              .alignItems(VerticalAlign.Center)
              .onClick(() => this.toggleCleanupItemSelection(item.local_id))
            }
            .width('100%')
            .aspectRatio(1)
            .opacity(this.isCleanupItemSelected(item.local_id) ? 1.0 : 0.45)
          }
        }, (item: PendingLocalCleanupDto) => `clean_${item.local_id}_${item.immich_asset_id}`)
      }
      .columnsTemplate('1fr 1fr 1fr')
      .columnsGap(3)
      .rowsGap(3)
      .width('100%')
      .layoutWeight(1)
      .padding(4)
      .onReachEnd(() => {
        if (this.plan !== null && this.cleanupVisibleCount < this.plan.manifest.pending_local_cleanup.length) {
          this.cleanupVisibleCount += 30;
        }
      })

      Row({ space: 12 }) {
        Text('常规同步不会自动删本机 · 云端留存区不受影响')
          .fontSize(12)
          .fontColor('#64748B')
          .layoutWeight(1)
          .maxLines(2)

        Button(`清理已选 (${this.effectiveSelectedCleanupIds().length})`)
          .height(40)
          .padding({ left: 18, right: 18 })
          .type(ButtonType.Capsule)
          .backgroundColor('#E11D48')
          .fontColor(Color.White)
          .fontWeight(FontWeight.Medium)
          .enabled(!this.isBusy && this.effectiveSelectedCleanupIds().length > 0)
          .onClick(() => {
            const ids: string[] = this.effectiveSelectedCleanupIds();
            if (ids.length > 0) {
              this.onCleanPendingLocal(ids);
            }
          })
      }
      .width('100%')
      .padding({ left: 14, right: 14, top: 10, bottom: 12 })
      .backgroundColor(Color.White)
      .shadow({ radius: 10, color: '#14000000', offsetY: -2 })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }

  private bottomSubSummaryText(): string {
    if (this.plan === null) {
      return '';
    }
    const uploadText: string = this.options.enableUpload
      ? `待上传 ${this.selectedUploadItemCount()} 项`
      : '上传已关闭';
    const delCount: number = this.plan.manifest.deleted_candidates.length;
    if (delCount <= 0) {
      return uploadText;
    }
    const delText: string = this.options.enableArchiveDeletes
      ? `待留存 ${delCount} 项`
      : `留存已关(${delCount})`;
    return `${uploadText} · ${delText}`;
  }

  build() {
    Stack() {
      if (this.plan === null) {
        Column({ space: 12 }) {
          Text('🖼')
            .fontSize(44)
          Text('尚未生成同步预览')
            .fontSize(18)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')
          Text('扫描预览完全只读，不会修改手机图库或 Immich。扫描后可直观查看每个云端相册的封面与缩略图网格，并按相册勾选拉取。')
            .fontSize(13)
            .fontColor('#64748B')
            .textAlign(TextAlign.Center)
            .lineHeight(20)
          Button('立即扫描预览')
            .type(ButtonType.Capsule)
            .backgroundColor('#2563EB')
            .fontColor(Color.White)
            .height(42)
            .padding({ left: 24, right: 24 })
            .enabled(!this.isBusy)
            .onClick(() => this.onRescan())
        }
        .width('100%')
        .height('100%')
        .padding(28)
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
        .backgroundColor('#F1F5F9')
      } else if (this.openedCloudAlbum !== null) {
        this.CloudAlbumDetailView()
      } else if (this.openedLocalAlbum !== null) {
        this.LocalAlbumDetailView()
      } else if (this.openedDeletedList) {
        this.DeletedDetailView()
      } else if (this.openedCleanupList) {
        this.PendingCleanupDetailView()
      } else {
        Column() {
          Scroll() {
            Column({ space: 14 }) {
              // Top bar + reactive DirectionChip components
              Column({ space: 10 }) {
                Row() {
                  Text('同步方向与相册筛选')
                    .fontSize(16)
                    .fontWeight(FontWeight.Bold)
                    .fontColor('#0F172A')
                  Blank()
                  Button('重新扫描')
                    .height(30)
                    .fontSize(12)
                    .type(ButtonType.Capsule)
                    .backgroundColor('#EFF6FF')
                    .fontColor('#1D4ED8')
                    .enabled(!this.isBusy)
                    .onClick(() => this.onRescan())
                }
                .width('100%')

                Row({ space: 8 }) {
                  DirectionChip({
                    label: '上传新增',
                    active: this.options.enableUpload,
                    onToggle: () => {
                      const next: SyncOptions = this.options.clone();
                      next.enableUpload = !next.enableUpload;
                      this.onOptionsChange(next);
                    }
                  })
                  DirectionChip({
                    label: '拉取云端',
                    active: this.options.enablePull,
                    onToggle: () => {
                      const next: SyncOptions = this.options.clone();
                      next.enablePull = !next.enablePull;
                      this.onOptionsChange(next);
                    }
                  })
                  DirectionChip({
                    label: '归档已删',
                    active: this.options.enableArchiveDeletes,
                    onToggle: () => {
                      const next: SyncOptions = this.options.clone();
                      next.enableArchiveDeletes = !next.enableArchiveDeletes;
                      this.onOptionsChange(next);
                    }
                  })
                }
                .width('100%')
              }
              .width('100%')
              .padding(14)
              .backgroundColor(Color.White)
              .borderRadius(16)

              // Local Deleted Candidates -> Immich Retention Album preview card
              if (this.plan.manifest.deleted_candidates.length > 0) {
                Column({ space: 10 }) {
                  Row() {
                    Text(`本机已删 · 待留存（${this.plan.manifest.deleted_candidates.length} 项）`)
                      .fontSize(15)
                      .fontWeight(FontWeight.Bold)
                      .fontColor('#92400E')
                    Blank()
                    Text('查看全部 ›')
                      .fontSize(13)
                      .fontColor('#D97706')
                      .onClick(() => this.openDeletedListView())
                  }
                  .width('100%')

                  if (this.plan.manifest.requires_delete_confirm) {
                    Text(
                      `⚠️ 已触发删除熔断` +
                      (this.plan.manifest.delete_confirm_reason ? `：${this.plan.manifest.delete_confirm_reason}` : '') +
                      `（同步时会弹窗二次确认）`
                    )
                      .fontSize(12)
                      .fontColor('#B45309')
                      .width('100%')
                      .lineHeight(17)
                  }

                  Grid() {
                    ForEach(this.visibleDeletedItems(8), (item: DeletedCandidateDto) => {
                      GridItem() {
                        RemoteThumbTile({
                          assetId: item.immich_asset_id,
                          sizeMode: 'thumbnail',
                          cornerRadius: 8,
                          showVideoBadge: false,
                          thumbCache: this.thumbCache
                        })
                          .width('100%')
                          .aspectRatio(1)
                          .onClick(() => this.openDeletedLightbox(item))
                      }
                    }, (item: DeletedCandidateDto) => `del_prev_${item.local_id}_${item.immich_asset_id}`)
                  }
                  .columnsTemplate('1fr 1fr 1fr 1fr')
                  .columnsGap(6)
                  .rowsGap(6)
                  .width('100%')
                }
                .width('100%')
                .padding(14)
                .backgroundColor('#FFFBEB')
                .borderRadius(16)
                .border({ width: 1, color: '#FDE68A' })
                .opacity(this.options.enableArchiveDeletes ? 1.0 : 0.45)
              }

              // Cross-device deleted -> Opt-in local cleanup preview card
              if (this.plan.manifest.pending_local_cleanup.length > 0) {
                Column({ space: 10 }) {
                  Row({ space: 10 }) {
                    Text(`其他设备已删 · 本机待清理（${this.plan.manifest.pending_local_cleanup.length} 项）`)
                      .fontSize(15)
                      .fontWeight(FontWeight.Bold)
                      .fontColor('#9F1239')
                      .layoutWeight(1)
                      .maxLines(1)
                      .textOverflow({ overflow: TextOverflow.Ellipsis })
                    Text('查看全部 ›')
                      .fontSize(13)
                      .fontColor('#BE123C')
                      .onClick(() => this.openCleanupListView())
                  }
                  .width('100%')

                  Text('已在其他设备移入云端留存区，常规同步不会自动删除本机照片；可逐张复核或按需一键清理本机副本')
                    .fontSize(12)
                    .fontColor('#881337')
                    .width('100%')
                    .lineHeight(17)

                  Grid() {
                    ForEach(this.visibleCleanupItems(8), (item: PendingLocalCleanupDto) => {
                      GridItem() {
                        if (this.findLocalForCleanup(item.local_id) !== null) {
                          LocalThumbTile({
                            item: this.findLocalForCleanup(item.local_id),
                            gallery: this.gallery,
                            cornerRadius: 8
                          })
                            .width('100%')
                            .aspectRatio(1)
                            .onClick(() => this.openCleanupLightbox(item))
                        } else {
                          RemoteThumbTile({
                            assetId: item.immich_asset_id,
                            sizeMode: 'thumbnail',
                            cornerRadius: 8,
                            showVideoBadge: false,
                            thumbCache: this.thumbCache
                          })
                            .width('100%')
                            .aspectRatio(1)
                            .onClick(() => this.openCleanupLightbox(item))
                        }
                      }
                    }, (item: PendingLocalCleanupDto) => `clean_prev_${item.local_id}_${item.immich_asset_id}`)
                  }
                  .columnsTemplate('1fr 1fr 1fr 1fr')
                  .columnsGap(6)
                  .rowsGap(6)
                  .width('100%')

                  Row({ space: 10 }) {
                    Button('逐张挑选清理')
                      .height(34)
                      .fontSize(12)
                      .type(ButtonType.Capsule)
                      .backgroundColor(Color.White)
                      .fontColor('#BE123C')
                      .border({ width: 1, color: '#FDA4AF' })
                      .layoutWeight(1)
                      .onClick(() => this.openCleanupListView())

                    Button(`一键清理本机 (${this.plan.manifest.pending_local_cleanup.length})`)
                      .height(34)
                      .fontSize(12)
                      .type(ButtonType.Capsule)
                      .backgroundColor('#E11D48')
                      .fontColor(Color.White)
                      .layoutWeight(1)
                      .enabled(!this.isBusy)
                      .onClick(() => this.onCleanPendingLocal(this.allCleanupLocalIds()))
                  }
                  .width('100%')
                }
                .width('100%')
                .padding(14)
                .backgroundColor('#FFF1F2')
                .borderRadius(16)
                .border({ width: 1, color: '#FECDD3' })
              }

              // Cloud Pull Albums 2-Column Visual Grid
              if (this.plan.manifest.pull_summary.albums.length > 0) {
                Column({ space: 10 }) {
                  Row() {
                    Text(`云端待拉取相册（${this.plan.manifest.pull_summary.albums.length} 个）`)
                      .fontSize(15)
                      .fontWeight(FontWeight.Bold)
                      .fontColor('#0F172A')
                    Blank()
                    Text('全选')
                      .fontSize(13)
                      .fontColor('#2563EB')
                      .margin({ right: 12 })
                      .onClick(() => this.selectAllCloudAlbums())
                    Text('清空')
                      .fontSize(13)
                      .fontColor('#64748B')
                      .onClick(() => this.clearAllCloudAlbums())
                  }
                  .width('100%')

                  Grid() {
                    ForEach(this.plan.manifest.pull_summary.albums, (album: PullAlbumSummaryDto) => {
                      GridItem() {
                        CloudAlbumCard({
                          coverAssetId: album.cover_asset_id || '',
                          title: resolveDisplayAlbumName(album.album_name, this.settings.defaultUnassignedAlbum),
                          subtitle: `${album.missing_count} 项 · ${formatBytes(album.missing_bytes)}`,
                          selected: this.isAlbumSelected(album.album_name),
                          thumbCache: this.thumbCache,
                          onToggleSelect: () => this.toggleCloudAlbumSelection(album.album_name),
                          onOpenAlbum: () => this.openCloudAlbum(album)
                        })
                      }
                    }, (album: PullAlbumSummaryDto) => albumKeyOf(album.album_name))
                  }
                  .columnsTemplate('1fr 1fr')
                  .columnsGap(10)
                  .rowsGap(10)
                  .width('100%')
                  .opacity(this.options.enablePull ? 1.0 : 0.45)
                }
                .width('100%')
              }

              // Local Upload Albums 2-Column Visual Grid
              if (this.plan.uploadAlbums.length > 0) {
                Column({ space: 10 }) {
                  Row({ space: 8 }) {
                    Text(`本机待上传相册（已选 ${this.selectedUploadItemCount()} 项）`)
                      .fontSize(15)
                      .fontWeight(FontWeight.Bold)
                      .fontColor('#0F172A')
                      .layoutWeight(1)
                    Text('全选')
                      .fontSize(13)
                      .fontColor('#2563EB')
                      .onClick(() => this.selectAllUploadAlbums())
                    Text('全不选')
                      .fontSize(13)
                      .fontColor('#64748B')
                      .onClick(() => this.clearAllUploadAlbums())
                  }
                  .width('100%')

                  Grid() {
                    ForEach(this.plan.uploadAlbums, (album: LocalAlbumSummary) => {
                      GridItem() {
                        LocalAlbumCard({
                          coverItem: album.coverItem,
                          gallery: this.gallery,
                          title: resolveDisplayAlbumName(album.albumName, '本机图库'),
                          subtitle: `${album.count} 项 · ${formatBytes(album.totalBytes)}`,
                          selected: this.isUploadAlbumSelected(album.albumName),
                          onToggleSelect: () => this.toggleUploadAlbumSelection(album.albumName),
                          onOpenAlbum: () => this.openLocalAlbum(album)
                        })
                      }
                    }, (album: LocalAlbumSummary) => `local_${albumKeyOf(album.albumName)}`)
                  }
                  .columnsTemplate('1fr 1fr')
                  .columnsGap(10)
                  .rowsGap(10)
                  .width('100%')
                  .opacity(this.options.enableUpload ? 1.0 : 0.45)
                }
                .width('100%')
              }
            }
            .width('100%')
            .padding({ left: 16, right: 16, top: 12, bottom: 20 })
          }
          .layoutWeight(1)
          .scrollBar(BarState.Off)

          // Fixed Bottom Sync Action Bar
          Row({ space: 12 }) {
            Column({ space: 2 }) {
              Text(this.selectedPullSummaryText())
                .fontSize(13)
                .fontWeight(FontWeight.Bold)
                .fontColor('#0F172A')
              Text(this.bottomSubSummaryText())
                .fontSize(12)
                .fontColor('#64748B')
            }
            .layoutWeight(1)
            .alignItems(HorizontalAlign.Start)

            Button('按勾选同步')
              .height(42)
              .padding({ left: 20, right: 20 })
              .type(ButtonType.Capsule)
              .backgroundColor('#2563EB')
              .fontColor(Color.White)
              .fontWeight(FontWeight.Medium)
              .enabled(!this.isBusy)
              .onClick(() => this.onStartSync())
          }
          .width('100%')
          .padding({ left: 16, right: 16, top: 10, bottom: 12 })
          .backgroundColor(Color.White)
          .shadow({ radius: 10, color: '#14000000', offsetY: -2 })
        }
        .width('100%')
        .height('100%')
        .backgroundColor('#F1F5F9')
      }

      if (
        this.lightboxRemote !== null ||
        this.lightboxLocal !== null ||
        this.lightboxDeleted !== null ||
        this.lightboxCleanup !== null
      ) {
        this.LightboxOverlay()
      }
    }
    .width('100%')
    .height('100%')
  }
}
