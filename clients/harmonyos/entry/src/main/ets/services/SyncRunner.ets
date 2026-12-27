import { common } from '@kit.AbilityKit';
import { fileIo } from '@kit.CoreFileKit';
import { util } from '@kit.ArkTS';
import { photoAccessHelper } from '@kit.MediaLibraryKit';
import {
  AckPulledItemDto,
  AckPulledRequest,
  AckPulledResponse,
  albumKeyOf,
  albumNameFromKey,
  CheckHashesResponse,
  ConfirmDeletesResponse,
  DeletedCandidateDto,
  DeviceTimestampItemDto,
  DeviceTimestampsResponse,
  DownloadedFileResult,
  FailedSyncItem,
  HashCheckItemDto,
  InsertedAssetResult,
  LocalAlbumSummary,
  LocalMediaItem,
  ManifestItemDto,
  ManifestResponse,
  PullAssetItemDto,
  PullBatchResponse,
  SyncOptions,
  SyncPlan,
  SyncProgress,
  SyncRunState,
  SyncSettings
} from '../models/SyncModels';
import { clampInt, formatBytes, sanitizeExtension, toErrorMessage } from '../utils/Formatters';
import { CoordinatorApi } from './CoordinatorApi';
import { GalleryRepository, HdrHeicConvertResult, PreparedImageResult, RawAndPayloadSha1 } from './GalleryRepository';

interface PendingReceipt {
  server: string;
  request: AckPulledRequest;
}

class SyncCancelledError extends Error {
  constructor() {
    super('用户已停止同步');
    this.name = 'SyncCancelledError';
  }
}

class AsyncSemaphore {
  private maxPermits: number;
  private available: number;
  private waiters: (() => void)[] = [];

  constructor(maxPermits: number) {
    this.maxPermits = Math.max(1, maxPermits);
    this.available = this.maxPermits;
  }

  async acquire(): Promise<void> {
    if (this.available > 0) {
      this.available--;
      return;
    }
    await new Promise<void>((resolve: () => void) => {
      this.waiters.push(resolve);
    });
  }

  release(): void {
    const next: (() => void) | undefined = this.waiters.shift();
    if (next !== undefined) {
      next();
    } else if (this.available < this.maxPermits) {
      this.available++;
    }
  }

  async withPermit<T>(task: () => Promise<T>): Promise<T> {
    await this.acquire();
    try {
      return await task();
    } finally {
      this.release();
    }
  }
}

class SpeedTracker {
  private totalBytes: number = 0;
  private windowBytes: number = 0;
  private lastSampleMs: number = Date.now();
  private onUpdate: (totalBytes: number, speedBps: number) => void;

  constructor(onUpdate: (totalBytes: number, speedBps: number) => void) {
    this.onUpdate = onUpdate;
  }

  add(delta: number): void {
    if (delta <= 0) {
      return;
    }
    this.totalBytes += delta;
    this.windowBytes += delta;
    const now: number = Date.now();
    const elapsed: number = now - this.lastSampleMs;
    if (elapsed >= 500) {
      const wb: number = this.windowBytes;
      this.windowBytes = 0;
      this.lastSampleMs = now;
      const speed: number = (wb * 1000.0) / elapsed;
      this.onUpdate(this.totalBytes, speed);
    }
  }

  resetSpeed(): void {
    this.windowBytes = 0;
    this.lastSampleMs = Date.now();
    this.onUpdate(this.totalBytes, 0);
  }
}

export class SyncController {
  private paused: boolean = false;
  private cancelled: boolean = false;
  private resumeWaiters: (() => void)[] = [];

  reset(): void {
    this.paused = false;
    this.cancelled = false;
    this.wakeAll();
  }

  pause(): void {
    this.paused = true;
  }

  resume(): void {
    this.paused = false;
    this.wakeAll();
  }

  cancel(): void {
    this.cancelled = true;
    this.paused = false;
    this.wakeAll();
  }

  isPaused(): boolean {
    return this.paused;
  }

  isCancelled(): boolean {
    return this.cancelled;
  }

  private wakeAll(): void {
    const list: (() => void)[] = this.resumeWaiters.splice(0, this.resumeWaiters.length);
    for (let i: number = 0; i < list.length; i++) {
      list[i]();
    }
  }

  async checkPauseOrCancel(
    onEnterPause?: () => Promise<void>,
    onResume?: () => void
  ): Promise<void> {
    if (this.cancelled) {
      throw new SyncCancelledError();
    }
    if (this.paused) {
      if (onEnterPause !== undefined) {
        await onEnterPause();
      }
      while (this.paused && !this.cancelled) {
        await new Promise<void>((resolve: () => void) => {
          this.resumeWaiters.push(resolve);
        });
      }
      if (this.cancelled) {
        throw new SyncCancelledError();
      }
      if (onResume !== undefined) {
        onResume();
      }
    }
  }
}

interface HashResultPair {
  item: LocalMediaItem;
  dto: HashCheckItemDto;
}

interface DownloadTaskOutcome {
  asset: PullAssetItemDto;
  result: DownloadedFileResult | null;
  errorMsg: string | null;
  cancelled: boolean;
  overrideExt: string | null;
  hdrConverted: boolean;
  hdrFallbackUsed: boolean;
  liveVideoPath: string | null;
}

function sleepMs(ms: number): Promise<void> {
  return new Promise<void>((resolve: () => void) => {
    setTimeout(() => resolve(), ms);
  });
}

function cleanDirectoryFiles(dirPath: string): void {
  try {
    if (!fileIo.accessSync(dirPath)) {
      return;
    }
    const entries: string[] = fileIo.listFileSync(dirPath);
    for (let i: number = 0; i < entries.length; i++) {
      try {
        fileIo.unlinkSync(`${dirPath}/${entries[i]}`);
      } catch (_) {
        // ignore individual file cleanup error
      }
    }
  } catch (_) {
    // ignore
  }
}

function safeDeleteFile(path: string): void {
  try {
    if (fileIo.accessSync(path)) {
      fileIo.unlinkSync(path);
    }
  } catch (_) {
    // ignore
  }
}

export class SyncRunner {
  private context: common.UIAbilityContext;
  private gallery: GalleryRepository;
  readonly controller: SyncController = new SyncController();

  constructor(context: common.UIAbilityContext, gallery: GalleryRepository) {
    this.context = context;
    this.gallery = gallery;
  }

  private isNonRetryableError(msg: string): boolean {
    return /\bHTTP\s+(400|401|403|404|405|409|413|422)\b|\((400|401|403|404|405|409|413|422)\)/.test(msg);
  }

  private async withRetry<T>(
    maxRetries: number,
    label: string,
    onLog: (msg: string) => void,
    task: () => Promise<T>
  ): Promise<T> {
    let attempt: number = 0;
    while (true) {
      await this.controller.checkPauseOrCancel();
      try {
        return await task();
      } catch (err) {
        if (err instanceof SyncCancelledError) {
          throw err;
        }
        const msg: string = toErrorMessage(err as Object);
        if (this.isNonRetryableError(msg) || attempt >= maxRetries) {
          throw new Error(msg);
        }
        attempt++;
        const expMs: number = Math.min(15000, 1000 * Math.pow(2, Math.min(attempt - 1, 4)));
        const jitterMs: number = Math.floor(Math.random() * 400);
        const backoffMs: number = expMs + jitterMs;
        onLog(`⚠️ ${label} 失败（第 ${attempt}/${maxRetries} 次重试，${(backoffMs / 1000).toFixed(1)}s 后）：${msg}`);
        await sleepMs(backoffMs);
      }
    }
  }

  private async saveReceipt(settings: SyncSettings, req: AckPulledRequest): Promise<string> {
    const path: string = this.context.filesDir + '/pull-ack-' + util.generateRandomUUID(true) + '.json';
    const staging: string = path + '.partial';
    const receipt: PendingReceipt = { server: settings.serverUrl.trim(), request: req };
    const output: fileIo.File = await fileIo.open(staging, fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE);
    try {
      const bytes: Uint8Array = new util.TextEncoder().encodeInto(JSON.stringify(receipt));
      if (await fileIo.write(output.fd, bytes.buffer) !== bytes.byteLength) {
        throw new Error('落盘确认记录写入不完整');
      }
      await fileIo.fsync(output.fd);
    } finally {
      await fileIo.close(output);
    }
    await fileIo.rename(staging, path);
    return path;
  }

  private async recoverReceipts(settings: SyncSettings, api: CoordinatorApi,
    local: Map<string, LocalMediaItem>, onLog: (msg: string) => void): Promise<void> {
    const names: string[] = await fileIo.listFile(this.context.filesDir);
    for (let i: number = 0; i < names.length; i++) {
      if (!names[i].startsWith('pull-ack-') || !names[i].endsWith('.json')) continue;
      const path: string = this.context.filesDir + '/' + names[i];
      const receipt: PendingReceipt = JSON.parse(await fileIo.readText(path)) as PendingReceipt;
      if (receipt.server !== settings.serverUrl.trim() || receipt.request.device_id !== settings.deviceId.trim()) continue;
      const valid: AckPulledItemDto[] = [];
      for (let j: number = 0; j < receipt.request.items.length; j++) {
        await this.controller.checkPauseOrCancel();
        const row: AckPulledItemDto = receipt.request.items[j];
        const item: LocalMediaItem | undefined = local.get(row.local_id);
        if (item !== undefined && item.fileSize === row.file_size &&
          await this.gallery.computeSha1Hex(item.uri) === row.local_sha1) {
          valid.push(row);
        }
      }
      if (valid.length > 0) {
        const replay: AckPulledRequest = {
          device_id: settings.deviceId.trim(), items: valid, cursor_taken_at: null, cursor_asset_id: null
        };
        const result: AckPulledResponse = await api.ackPulled(replay);
        if (result.acknowledged !== valid.length) throw new Error('落盘确认数量不一致');
        onLog('已核验补报 ' + String(valid.length) + ' 项');
      }
      await fileIo.unlink(path);
    }
  }

  /**
   * Preview registers the HarmonyOS device, recovers verified receipts, scans PhotoAccessHelper metadata,
   * submits manifest diff, groups local upload albums, and fetches initial pull preview.
   */
  async scanAndPreview(
    settings: SyncSettings,
    onProgress: (p: SyncProgress) => void,
    onLog: (msg: string) => void
  ): Promise<SyncPlan> {
    this.controller.reset();
    const prog: SyncProgress = new SyncProgress();
    prog.runState = SyncRunState.SCANNING;
    prog.phase = '正在扫描本机鸿蒙图库并生成预览...';
    onProgress(prog.clone());

    const api: CoordinatorApi = new CoordinatorApi(settings.serverUrl, settings.syncToken);

    try {
      onLog('🔍 注册鸿蒙设备并连接协调服务...');
      await api.registerDevice({
        device_id: settings.deviceId.trim(),
        platform: 'harmonyos',
        device_name: settings.deviceName.trim() || 'HarmonyOS'
      });

      onLog('🔍 扫描本机图库轻量元数据清单...');
      const localItems: LocalMediaItem[] = await this.gallery.scanAllMedia();
      const localById: Map<string, LocalMediaItem> = new Map<string, LocalMediaItem>();
      const manifestItems: ManifestItemDto[] = [];
      for (let i: number = 0; i < localItems.length; i++) {
        const it: LocalMediaItem = localItems[i];
        localById.set(it.localId, it);
        manifestItems.push({
          local_id: it.localId,
          file_size: it.fileSize,
          modified_at: it.modifiedAtSeconds,
          taken_at: it.takenAtSeconds
        });
      }

      const availBytes: number = await this.gallery.availableStorageBytes();
      onLog(`扫描完成：本机 ${localItems.length} 项，可用空间 ${formatBytes(availBytes)}`);

      const complete: boolean = this.gallery.scanComplete && localItems.length > 0 && await this.gallery.hasGalleryPermissions();
      if (!complete) onLog('⚠️ 权限或扫描不完整，本次禁止删除传播');
      if (complete) await this.recoverReceipts(settings, api, localById, onLog);
      const manifest: ManifestResponse = await api.submitManifest({
        scan_complete: complete,
        device_id: settings.deviceId.trim(),
        available_storage_bytes: availBytes,
        items: manifestItems
      });

      const uploadCandidates: LocalMediaItem[] = [];
      let uploadBytes: number = 0;
      for (let i: number = 0; i < manifest.need_hash_local_ids.length; i++) {
        const lid: string = manifest.need_hash_local_ids[i];
        const found: LocalMediaItem | undefined = localById.get(lid);
        if (found !== undefined) {
          uploadCandidates.push(found);
          uploadBytes += found.fileSize;
        }
      }

      // Group upload candidates by local album name
      const albumGroups: Map<string, LocalMediaItem[]> = new Map<string, LocalMediaItem[]>();
      for (let i: number = 0; i < uploadCandidates.length; i++) {
        const item: LocalMediaItem = uploadCandidates[i];
        const key: string = albumKeyOf(item.albumName);
        let arr: LocalMediaItem[] | undefined = albumGroups.get(key);
        if (arr === undefined) {
          arr = [];
          albumGroups.set(key, arr);
        }
        arr.push(item);
      }

      const uploadAlbums: LocalAlbumSummary[] = [];
      albumGroups.forEach((list: LocalMediaItem[], key: string) => {
        list.sort((a: LocalMediaItem, b: LocalMediaItem) => b.takenAtSeconds - a.takenAtSeconds);
        let groupBytes: number = 0;
        for (let i: number = 0; i < list.length; i++) {
          groupBytes += list[i].fileSize;
        }
        uploadAlbums.push(
          new LocalAlbumSummary(
            albumNameFromKey(key),
            list.length,
            groupBytes,
            list.length > 0 ? list[0] : null,
            list
          )
        );
      });
      uploadAlbums.sort((a: LocalAlbumSummary, b: LocalAlbumSummary) => b.count - a.count);

      let pullPreviewItems: PullAssetItemDto[] = [];
      if (manifest.pull_summary.missing_count > 0) {
        const previewResp: PullBatchResponse = await api.pullBatch(settings.deviceId.trim(), 30, null, null, null, 'DESC');
        pullPreviewItems = previewResp.items;
      }

      const plan: SyncPlan = new SyncPlan(
        localItems,
        localById,
        availBytes,
        manifest,
        uploadCandidates,
        uploadBytes,
        uploadAlbums,
        pullPreviewItems
      );

      onLog(
        `📋 预览就绪：待查重/上传 ${uploadCandidates.length} 项（${formatBytes(uploadBytes)}），` +
        `待拉取 ${manifest.pull_summary.missing_count} 项 / ${manifest.pull_summary.albums.length} 个云端相册` +
        `（${formatBytes(manifest.pull_summary.missing_total_bytes)}），` +
        `本机已删 ${manifest.deleted_candidates.length} 项`
      );

      const doneProg: SyncProgress = new SyncProgress();
      doneProg.runState = SyncRunState.IDLE;
      doneProg.phase = '预览已就绪，请确认后开始同步';
      onProgress(doneProg);

      return plan;
    } catch (err) {
      const failProg: SyncProgress = new SyncProgress();
      failProg.runState = SyncRunState.FAILED;
      failProg.phase = `扫描失败：${toErrorMessage(err as Object)}`;
      onProgress(failProg);
      throw new Error(toErrorMessage(err as Object));
    }
  }

  /**
   * Executes full or selective bidirectional sync with deletion circuit breaker,
   * concurrent SHA-1 dedup, dual-lane upload, and pipelined download + strict ASC serial write-back.
   */
  async executeSync(
    settings: SyncSettings,
    options: SyncOptions,
    existingPlan: SyncPlan | null,
    onProgress: (p: SyncProgress) => void,
    onLog: (msg: string) => void,
    onConfirmDeletes: (candidates: DeletedCandidateDto[], reason: string | null) => Promise<boolean>
  ): Promise<void> {
    const plan: SyncPlan = existingPlan !== null
      ? existingPlan
      : await this.scanAndPreview(settings, onProgress, onLog);

    this.controller.reset();
    const api: CoordinatorApi = new CoordinatorApi(settings.serverUrl, settings.syncToken);
    const state: SyncProgress = new SyncProgress();
    const failedList: FailedSyncItem[] = [];

    let uploadedCount: number = 0;
    let linkedCount: number = 0;
    let pulledCount: number = 0;
    let archivedCount: number = 0;

    let lastProgressEmitMs: number = 0;

    const emitProgress = (
      phase: string,
      current: number,
      total: number,
      runState: SyncRunState = SyncRunState.RUNNING,
      force: boolean = false
    ): void => {
      const prevPhase: string = state.phase;
      const prevState: SyncRunState = state.runState;
      state.runState = runState;
      state.phase = phase;
      state.current = current;
      state.total = total;
      state.uploadedCount = uploadedCount;
      state.linkedCount = linkedCount;
      state.pulledCount = pulledCount;
      state.archivedCount = archivedCount;
      state.failedItems = failedList.slice();
      const now: number = Date.now();
      const mustEmit: boolean = force ||
        runState !== SyncRunState.RUNNING ||
        runState !== prevState ||
        phase !== prevPhase ||
        (total > 0 && current >= total) ||
        (now - lastProgressEmitMs >= 250);
      if (mustEmit) {
        lastProgressEmitMs = now;
        onProgress(state.clone());
      }
    };

    const speedTracker: SpeedTracker = new SpeedTracker((totalBytes: number, speedBps: number) => {
      state.bytesTransferred = totalBytes;
      state.speedBytesPerSec = speedBps;
      lastProgressEmitMs = Date.now();
      onProgress(state.clone());
    });

    const gate = async (
      phaseBefore: string,
      current: number,
      total: number,
      onPauseFlush?: () => Promise<void>
    ): Promise<void> => {
      await this.controller.checkPauseOrCancel(
        async () => {
          speedTracker.resetSpeed();
          if (onPauseFlush !== undefined) {
            await onPauseFlush();
          }
          onLog('⏸️ 同步已暂停，进度已安全保存');
          emitProgress('已暂停（点击继续恢复）', current, total, SyncRunState.PAUSED);
        },
        () => {
          onLog('▶️ 同步已继续');
          emitProgress(phaseBefore, current, total, SyncRunState.RUNNING);
        }
      );
    };

    try {
      emitProgress('准备同步...', 0, 0, SyncRunState.RUNNING);

      if (plan.manifest.restored_from_retention_count > 0) {
        onLog(`♻️ 检测到 ${plan.manifest.restored_from_retention_count} 张照片已在 Immich Web 恢复`);
      }

      if (plan.manifest.pending_local_cleanup.length > 0) {
        onLog(`ℹ️ 提示：有 ${plan.manifest.pending_local_cleanup.length} 张本机照片已在其他设备移入留存区`);
      }

      // 1. Concurrent SHA-1 (+ EXIF-stripped payload SHA-1) dedup check FIRST so moved/re-indexed
      //    files link under their new local_id before confirmDeletes runs.
      const hasGalleryPerm: boolean = await this.gallery.hasGalleryPermissions();
      const initialManifestId: string = plan.manifest.manifest_id || '';
      const hasDeleteCandidates: boolean = options.enableArchiveDeletes &&
        initialManifestId.length > 0 &&
        plan.manifest.deleted_candidates.length > 0 &&
        hasGalleryPerm;
      const allowedUploadKeys: Set<string> | null = options.selectedUploadAlbumKeys !== null
        ? new Set<string>(options.selectedUploadAlbumKeys)
        : null;

      let needHash: LocalMediaItem[] = [];
      if (hasDeleteCandidates) {
        needHash = plan.uploadCandidates;
      } else if (options.enableUpload && plan.uploadCandidates.length > 0) {
        needHash = allowedUploadKeys === null
          ? plan.uploadCandidates
          : plan.uploadCandidates.filter((item: LocalMediaItem) => allowedUploadKeys.has(albumKeyOf(item.albumName)));
      }

      const toUpload: LocalMediaItem[] = [];
      if (needHash.length > 0) {
        const hashTotal: number = needHash.length;
        let hashedDone: number = 0;
        const hashConc: number = clampInt(settings.hashConcurrency, 1, 8);
        const hashSem: AsyncSemaphore = new AsyncSemaphore(hashConc);

        onLog(`⚡ 使用 ${hashConc} 并发计算 ${hashTotal} 项流式 SHA-1（含去 EXIF 图像流指纹）并查重...`);
        emitProgress(`并发计算 SHA-1（${hashConc}路）`, 0, hashTotal);

        const chunkSize: number = 200;
        for (let offset: number = 0; offset < needHash.length; offset += chunkSize) {
          await gate('并发计算 SHA-1', hashedDone, hashTotal);
          const chunk: LocalMediaItem[] = needHash.slice(offset, Math.min(offset + chunkSize, needHash.length));

          const promises: Promise<HashResultPair | null>[] = chunk.map((item: LocalMediaItem) => {
            return hashSem.withPermit(async (): Promise<HashResultPair | null> => {
              await gate('并发计算 SHA-1', hashedDone, hashTotal);
              try {
                const lowerMime: string = item.mimeType.toLowerCase();
                const lowerName: string = item.displayName.toLowerCase();
                const isJpegOrPng: boolean = item.mediaType.toUpperCase() === 'IMAGE' && (
                  lowerMime === 'image/jpeg' ||
                  lowerMime === 'image/jpg' ||
                  lowerMime === 'image/png' ||
                  lowerName.endsWith('.jpg') ||
                  lowerName.endsWith('.jpeg') ||
                  lowerName.endsWith('.png')
                );
                const hashes: RawAndPayloadSha1 = await this.gallery.computeRawAndPayloadSha1(item.uri, isJpegOrPng);
                hashedDone++;
                if (hashedDone % 10 === 0 || hashedDone === hashTotal) {
                  emitProgress('并发计算 SHA-1', hashedDone, hashTotal);
                }
                const dto: HashCheckItemDto = {
                  local_id: item.localId,
                  sha1: hashes.rawSha1,
                  payload_sha1: hashes.payloadSha1 !== null ? hashes.payloadSha1 : undefined,
                  file_size: item.fileSize,
                  modified_at: item.modifiedAtSeconds
                };
                return { item: item, dto: dto };
              } catch (err) {
                if (err instanceof SyncCancelledError) {
                  throw err;
                }
                hashedDone++;
                failedList.push(new FailedSyncItem('哈希', item.displayName, toErrorMessage(err as Object)));
                return null;
              }
            });
          });

          const settled: (HashResultPair | null)[] = await Promise.all(promises);
          const validPairs: HashResultPair[] = [];
          const dtoList: HashCheckItemDto[] = [];
          for (let i: number = 0; i < settled.length; i++) {
            const p: HashResultPair | null = settled[i];
            if (p !== null) {
              if (p.item.isMovingPhoto) {
                if (options.enableUpload &&
                  (allowedUploadKeys === null || allowedUploadKeys.has(albumKeyOf(p.item.albumName)))) {
                  toUpload.push(p.item);
                }
                continue;
              }
              validPairs.push(p);
              dtoList.push(p.dto);
            }
          }

          if (dtoList.length > 0) {
            const chk: CheckHashesResponse = await this.withRetry(settings.maxRetries, '批量哈希查重', onLog, async () => {
              return await api.checkHashes(settings.deviceId.trim(), dtoList);
            });
            const missingSet: Set<string> = new Set<string>(chk.missing_local_ids);
            const linkedInChunk: number = validPairs.length - missingSet.size;
            if (linkedInChunk > 0) {
              linkedCount += linkedInChunk;
            }
            if (options.enableUpload) {
              for (let i: number = 0; i < validPairs.length; i++) {
                const candidate: LocalMediaItem = validPairs[i].item;
                if (missingSet.has(candidate.localId) &&
                  (allowedUploadKeys === null || allowedUploadKeys.has(albumKeyOf(candidate.albumName)))) {
                  toUpload.push(candidate);
                }
              }
            }
          }
        }
      } else if (options.enableUpload && plan.uploadCandidates.length > 0) {
        onLog('⏭️ 未勾选任何本机待上传相册，跳过上传阶段');
      }

      // 2. Archive confirmed local deletions AFTER hash linking (refresh manifest if any moved files linked).
      if (hasDeleteCandidates) {
        let activeManifest: ManifestResponse = plan.manifest;
        if (linkedCount > 0) {
          const manifestItems: ManifestItemDto[] = [];
          for (let i: number = 0; i < plan.localItems.length; i++) {
            const it: LocalMediaItem = plan.localItems[i];
            manifestItems.push({
              local_id: it.localId,
              file_size: it.fileSize,
              modified_at: it.modifiedAtSeconds,
              taken_at: it.takenAtSeconds
            });
          }
          const complete: boolean = this.gallery.scanComplete && plan.localItems.length > 0 && hasGalleryPerm;
          activeManifest = await api.submitManifest({
            scan_complete: complete,
            device_id: settings.deviceId.trim(),
            available_storage_bytes: plan.availableStorageBytes,
            items: manifestItems
          });
        }
        const activeManifestId: string = activeManifest.manifest_id || '';
        if (activeManifestId.length > 0 && activeManifest.deleted_candidates.length > 0) {
          await gate('处理删除留存', 0, activeManifest.deleted_candidates.length);
          let proceed: boolean = true;
          if (activeManifest.requires_delete_confirm) {
            onLog(`⚠️ 触发删除熔断（${activeManifest.deleted_candidates.length} 张），等待确认...`);
            proceed = await onConfirmDeletes(
              activeManifest.deleted_candidates,
              activeManifest.delete_confirm_reason || null
            );
          }
          if (proceed) {
            const deleteIds: string[] = [];
            for (let i: number = 0; i < activeManifest.deleted_candidates.length; i++) {
              deleteIds.push(activeManifest.deleted_candidates[i].local_id);
            }
            const res: ConfirmDeletesResponse = await this.withRetry(settings.maxRetries, '归档留存', onLog, async () => {
              return await api.confirmDeletes(settings.deviceId.trim(), deleteIds, activeManifestId);
            });
            archivedCount = res.archived_count;
            onLog(`📦 已将 ${res.archived_count} 张本地删除照片移入 Immich 留存相册`);
          } else {
            onLog('⏭️ 已跳过本次删除归档确认');
          }
        } else if (linkedCount > 0) {
          onLog('🛡️ 检测到本地移动/重建索引的照片已重新关联，跳过误归档');
        }
      }

      // 3. Dual-lane upload for genuinely missing local files
      if (options.enableUpload && toUpload.length > 0) {
        if (true) {
          const threshold: number = settings.largeFileThresholdBytes;
          const smallFiles: LocalMediaItem[] = [];
          const largeFiles: LocalMediaItem[] = [];
          for (let i: number = 0; i < toUpload.length; i++) {
            if (toUpload[i].fileSize >= threshold) {
              largeFiles.push(toUpload[i]);
            } else {
              smallFiles.push(toUpload[i]);
            }
          }

          const uploadTotal: number = toUpload.length;
          let uploadDone: number = 0;
          const smallConc: number = clampInt(settings.smallUploadConcurrency, 1, 12);
          const largeConc: number = clampInt(settings.largeUploadConcurrency, 1, 4);

          onLog(
            `🚀 开始双车道上传：小文件 ${smallFiles.length} 个（${smallConc}并发），` +
            `大视频 ${largeFiles.length} 个（${largeConc}并发），已秒传关联 ${linkedCount} 个`
          );
          emitProgress('并发上传中', 0, uploadTotal);

          const smallSem: AsyncSemaphore = new AsyncSemaphore(smallConc);
          const largeSem: AsyncSemaphore = new AsyncSemaphore(largeConc);
          const lvUploadDir: string = `${this.context.cacheDir}/upload_tmp`;
          try {
            if (!fileIo.accessSync(lvUploadDir)) {
              fileIo.mkdirSync(lvUploadDir);
            }
          } catch (_) {
            // ignore
          }
          let lvSeq: number = 0;

          const smallJobs: Promise<void>[] = smallFiles.map((item: LocalMediaItem) => {
            return smallSem.withPermit(async () => {
              await gate('并发上传中', uploadDone, uploadTotal);
              let lvTmpPath: string | null = null;
              try {
                if (item.isMovingPhoto && item.photoAsset !== null && item.mediaType !== 'VIDEO') {
                  const candidatePath: string = `${lvUploadDir}/lv_${Date.now()}_${lvSeq++}.mp4`;
                  const exported: boolean = await this.gallery.exportMovingPhotoVideoToFile(
                    item.photoAsset,
                    candidatePath
                  );
                  if (exported) {
                    lvTmpPath = candidatePath;
                  }
                }
                if (item.isMovingPhoto && lvTmpPath === null) throw new Error('动态视频导出失败，未标记备份成功');
                const free: number = await this.gallery.availableStorageBytes();
                if (free > 0 && free < item.fileSize) throw new Error('上传临时空间不足');
                await this.withRetry(settings.maxRetries, `上传 ${item.displayName}`, onLog, async () => {
                  return await api.uploadStreaming(
                    this.context.cacheDir,
                    settings.deviceId.trim(),
                    item,
                    settings.syncAlbumsOnUpload,
                    (delta: number) => speedTracker.add(delta),
                    lvTmpPath
                  );
                });
                uploadedCount++;
              } catch (err) {
                if (err instanceof SyncCancelledError) {
                  throw err;
                }
                const msg: string = toErrorMessage(err as Object);
                failedList.push(new FailedSyncItem('上传', item.displayName, msg));
                onLog(`❌ 上传失败（已跳过）：${item.displayName} - ${msg}`);
              } finally {
                if (lvTmpPath !== null) {
                  safeDeleteFile(lvTmpPath);
                }
                uploadDone++;
                emitProgress('并发上传中', uploadDone, uploadTotal);
              }
            });
          });

          const largeJobs: Promise<void>[] = largeFiles.map((big: LocalMediaItem) => {
            return largeSem.withPermit(async () => {
              await gate('上传大视频', uploadDone, uploadTotal);
              onLog(`🎬 上传大文件：${big.displayName}（${formatBytes(big.fileSize)}）`);
              let lvTmpPath: string | null = null;
              try {
                if (big.isMovingPhoto && big.photoAsset !== null && big.mediaType !== 'VIDEO') {
                  const candidatePath: string = `${lvUploadDir}/lv_${Date.now()}_${lvSeq++}.mp4`;
                  const exported: boolean = await this.gallery.exportMovingPhotoVideoToFile(
                    big.photoAsset,
                    candidatePath
                  );
                  if (exported) {
                    lvTmpPath = candidatePath;
                  }
                }
                await this.withRetry(settings.maxRetries, `上传 ${big.displayName}`, onLog, async () => {
                  return await api.uploadStreaming(
                    this.context.cacheDir,
                    settings.deviceId.trim(),
                    big,
                    settings.syncAlbumsOnUpload,
                    (delta: number) => speedTracker.add(delta),
                    lvTmpPath
                  );
                });
                uploadedCount++;
              } catch (err) {
                if (err instanceof SyncCancelledError) {
                  throw err;
                }
                const msg: string = toErrorMessage(err as Object);
                failedList.push(new FailedSyncItem('上传', big.displayName, msg));
                onLog(`❌ 大文件上传失败（已跳过）：${big.displayName} - ${msg}`);
              } finally {
                if (lvTmpPath !== null) {
                  safeDeleteFile(lvTmpPath);
                }
                uploadDone++;
                emitProgress('并发上传中', uploadDone, uploadTotal);
              }
            });
          });

          await Promise.all(smallJobs.concat(largeJobs));
          onLog(`✅ 上传阶段完成：成功 ${uploadedCount}，秒传 ${linkedCount}`);
        } else {
          onLog(`⚡ 全部 ${linkedCount} 个新增文件均已秒传关联到 Immich 现有资产`);
        }
        }
      } else if (!options.enableUpload) {
        onLog('⏭️ 已按选择跳过上传阶段');
      } else {
        onLog('✓ 无新增文件需要上传');
      }

      // 3. Pipelined concurrent download + strictly ASC serial write-back into PhotoAccessHelper
      if (options.enablePull) {
        const allAlbums = plan.manifest.pull_summary.albums;
        const allAlbumKeys: Set<string> = new Set<string>();
        for (let i: number = 0; i < allAlbums.length; i++) {
          allAlbumKeys.add(albumKeyOf(allAlbums[i].album_name));
        }

        const selectedKeySet: Set<string> | null = options.selectedPullAlbumKeys !== null
          ? new Set<string>(options.selectedPullAlbumKeys)
          : null;

        let useAlbumFilter: boolean = false;
        if (selectedKeySet !== null && allAlbums.length > 0) {
          if (selectedKeySet.size !== allAlbumKeys.size) {
            useAlbumFilter = true;
          } else {
            allAlbumKeys.forEach((k: string) => {
              if (!selectedKeySet.has(k)) {
                useAlbumFilter = true;
              }
            });
          }
        }

        let targetMissingCount: number = plan.manifest.pull_summary.missing_count;
        let targetMissingBytes: number = plan.manifest.pull_summary.missing_total_bytes;
        if (useAlbumFilter && selectedKeySet !== null) {
          targetMissingCount = 0;
          targetMissingBytes = 0;
          for (let i: number = 0; i < allAlbums.length; i++) {
            const k: string = albumKeyOf(allAlbums[i].album_name);
            if (selectedKeySet.has(k)) {
              targetMissingCount += allAlbums[i].missing_count;
              targetMissingBytes += allAlbums[i].missing_bytes;
            }
          }
        }

        const storageOk: boolean = plan.availableStorageBytes <= 0 || plan.availableStorageBytes >= targetMissingBytes;
        if (useAlbumFilter && selectedKeySet !== null && selectedKeySet.size === 0) {
          onLog('⏭️ 未勾选任何云端相册，跳过拉取阶段');
        } else if (!storageOk) {
          onLog(`❌ 本机剩余空间不足！待拉取 ${targetMissingCount} 项（约 ${formatBytes(targetMissingBytes)}），已停止拉取`);
        } else {
          const pullTotal: number = Math.max(0, targetMissingCount);
          let selectedAlbumsForApi: (string | null)[] | null = null;
          if (useAlbumFilter && selectedKeySet !== null) {
            selectedAlbumsForApi = [];
            selectedKeySet.forEach((k: string) => {
              selectedAlbumsForApi!.push(albumNameFromKey(k));
            });
          }

          const filterDesc: string = selectedAlbumsForApi !== null ? `，已选 ${selectedAlbumsForApi.length} 个相册` : '';
          const dlConc: number = clampInt(settings.downloadConcurrency, 1, 16);
          const batchSize: number = clampInt(settings.pullBatchSize, 20, 500);
          onLog(`⬇️ 开始高速流水线升序拉取（预计 ${pullTotal} 项${filterDesc}，${dlConc} 并发 Keep-Alive 下载 + 批量归册）...`);
          emitProgress('流水线拉取中', 0, pullTotal, SyncRunState.RUNNING, true);

          await this.gallery.refreshUserAlbumCache();

          // Check which target cloud albums match an existing HarmonyOS User Album
          const targetAlbumNames: string[] = [];
          const seenAlbumNames: Set<string> = new Set<string>();
          if (selectedAlbumsForApi !== null) {
            for (let i: number = 0; i < selectedAlbumsForApi.length; i++) {
              const rawName: string | null = selectedAlbumsForApi[i];
              const effectiveName: string = (rawName !== null && rawName.trim().length > 0)
                ? rawName.trim()
                : settings.defaultUnassignedAlbum.trim();
              if (effectiveName.length > 0 && !seenAlbumNames.has(effectiveName)) {
                seenAlbumNames.add(effectiveName);
                targetAlbumNames.push(effectiveName);
              }
            }
          } else {
            for (let i: number = 0; i < allAlbums.length; i++) {
              if (allAlbums[i].missing_count <= 0) {
                continue;
              }
              const rawName: string | null = allAlbums[i].album_name;
              const effectiveName: string = (rawName !== null && rawName.trim().length > 0)
                ? rawName.trim()
                : settings.defaultUnassignedAlbum.trim();
              if (effectiveName.length > 0 && !seenAlbumNames.has(effectiveName)) {
                seenAlbumNames.add(effectiveName);
                targetAlbumNames.push(effectiveName);
              }
            }
          }
          const matchedUserAlbums: string[] = [];
          const missingUserAlbums: string[] = [];
          for (let i: number = 0; i < targetAlbumNames.length; i++) {
            const name: string = targetAlbumNames[i];
            if (this.gallery.hasMatchingUserAlbum(name)) {
              matchedUserAlbums.push(name);
            } else {
              missingUserAlbums.push(name);
            }
          }
          if (matchedUserAlbums.length > 0) {
            onLog(`📁 已匹配本机用户相册（拉取后自动归册）：${matchedUserAlbums.join('、')}`);
          }
          if (missingUserAlbums.length > 0) {
            onLog(
              `⚠️ 鸿蒙系统禁止三方应用自动新建相册，本机未找到同名用户相册：${missingUserAlbums.join('、')}。` +
              `照片将安全保存至「图库/Immich Mesh Sync」，如需自动归入对应相册，请先在华为图库手动新建同名用户相册后再同步。`
            );
          }

          const dlDir: string = `${this.context.cacheDir}/pull_tmp`;
          try {
            if (!fileIo.accessSync(dlDir)) {
              fileIo.mkdirSync(dlDir);
            }
          } catch (_) {
            // ignore
          }
          cleanDirectoryFiles(dlDir);

          const dlSem: AsyncSemaphore = new AsyncSemaphore(dlConc);
          let cursorTakenAt: number | null = null;
          let cursorAssetId: string | null = null;
          const ackBuffer: AckPulledItemDto[] = [];
          let lastAckedTakenAt: number | null = null;
          let lastAckedAssetId: string | null = null;
          let inFlightAck: Promise<void> = Promise.resolve();

          const pendingAlbumAssets: Map<string, photoAccessHelper.PhotoAsset[]> =
            new Map<string, photoAccessHelper.PhotoAsset[]>();
          let pendingAlbumCount: number = 0;

          const flushAlbumLinks = async (): Promise<number> => {
            if (pendingAlbumCount === 0) {
              return 0;
            }
            const tAlbumStart: number = Date.now();
            const albumNames: string[] = [];
            const assetLists: photoAccessHelper.PhotoAsset[][] = [];
            pendingAlbumAssets.forEach((assets: photoAccessHelper.PhotoAsset[], albName: string) => {
              albumNames.push(albName);
              assetLists.push(assets);
            });
            pendingAlbumAssets.clear();
            pendingAlbumCount = 0;
            for (let idx: number = 0; idx < albumNames.length; idx++) {
              if (assetLists[idx].length > 0) {
                await this.gallery.addAssetsToUserAlbumBatch(albumNames[idx], assetLists[idx]);
              }
            }
            return Date.now() - tAlbumStart;
          };

          const scheduleAckFlush = (): void => {
            if (ackBuffer.length === 0) {
              return;
            }
            const toSend: AckPulledItemDto[] = ackBuffer.splice(0, ackBuffer.length);
            const snapTakenAt: number | null = lastAckedTakenAt;
            const snapAssetId: string | null = lastAckedAssetId;
            const req: AckPulledRequest = {
              device_id: settings.deviceId.trim(),
              items: toSend,
              cursor_taken_at: snapTakenAt,
              cursor_asset_id: snapAssetId
            };
            inFlightAck = inFlightAck.then(async () => {
              try {
                const receiptPath: string = await this.saveReceipt(settings, req);
                const response: AckPulledResponse = await this.withRetry(settings.maxRetries, '落盘确认', onLog, async () => {
                  return await api.ackPulled(req);
                });
                if (response.acknowledged !== toSend.length) throw new Error('落盘确认数量不一致');
                await fileIo.unlink(receiptPath);
              } catch (err) {
                failedList.push(new FailedSyncItem('落盘确认', String(toSend.length), toErrorMessage(err as Object)));
                onLog(`⚠️ 落盘确认失败，待下次完整扫描复核：${toErrorMessage(err as Object)}`);
              }
            });
          };

          const flushAllBeforeStop = async (): Promise<void> => {
            await flushAlbumLinks();
            scheduleAckFlush();
            await inFlightAck;
          };

          let pendingDownloads: Promise<DownloadTaskOutcome>[] = [];
          let prefetchedBatchPromise: Promise<PullBatchResponse | null> | null = null;

          try {
            while (true) {
              await gate('流水线拉取中', pulledCount, pullTotal, flushAllBeforeStop);

              let batch: PullBatchResponse | null = null;
              if (prefetchedBatchPromise !== null) {
                batch = await prefetchedBatchPromise;
                prefetchedBatchPromise = null;
              }
              if (batch === null) {
                batch = await this.withRetry(settings.maxRetries, '获取拉取批次', onLog, async () => {
                  return await api.pullBatch(
                    settings.deviceId.trim(),
                    batchSize,
                    cursorTakenAt,
                    cursorAssetId,
                    selectedAlbumsForApi,
                    'ASC'
                  );
                });
              }

              if (batch.items.length === 0) {
                break;
              }

              const batchStartMs: number = Date.now();
              let batchBytes: number = 0;
              let batchInserted: number = 0;
              let batchHdrConverted: number = 0;
              let batchHdrFallback: number = 0;
              let batchMovingPhotos: number = 0;
              let sumNetMs: number = 0;
              let sumVerifyMs: number = 0;
              let sumInsertMs: number = 0;
              let batchAlbumMs: number = 0;

              // Launch downloads concurrently via rcp Keep-Alive pool, then write to PhotoAccessHelper strictly in ASC order!
              const downloadTasks: Promise<DownloadTaskOutcome>[] = batch.items.map((asset: PullAssetItemDto) => {
                return dlSem.withPermit(async (): Promise<DownloadTaskOutcome> => {
                  let liveVideoPath: string | null = null;
                  try {
                    await this.controller.checkPauseOrCancel();
                    const isVideo: boolean = asset.media_type.toUpperCase() === 'VIDEO' ||
                      asset.mime_type.toLowerCase().startsWith('video/');
                    const fileExt: string = sanitizeExtension(asset.original_filename, asset.mime_type, isVideo);
                    const tmpPath: string = `${dlDir}/${asset.immich_asset_id}.${fileExt}`;
                    let dl: DownloadedFileResult = await this.withRetry(
                      settings.maxRetries,
                      `下载 ${asset.original_filename}`,
                      onLog,
                      async () => {
                        return await api.downloadToTempFile(
                          asset.immich_asset_id,
                          settings.patchExifForNonExifImages,
                          tmpPath,
                          asset.raw_sha1,
                          (delta: number) => speedTracker.add(delta)
                        );
                      }
                    );

                    let effectiveExt: string = fileExt;
                    let overrideExt: string | null = null;
                    let hdrConverted: boolean = false;
                    let hdrFallbackUsed: boolean = false;

                    const explicitTz: number | null =
                      (asset.explicit_tz_offset_seconds !== undefined && asset.explicit_tz_offset_seconds !== null)
                        ? asset.explicit_tz_offset_seconds
                        : null;

                    if (!isVideo) {
                      const prepared: PreparedImageResult = await this.gallery.ensureImageRealExtAndExif(
                        dl.filePath,
                        effectiveExt,
                        dlDir,
                        asset.immich_asset_id,
                        settings.patchExifForNonExifImages,
                        asset.canonical_taken_at,
                        asset.tz_offset_seconds,
                        explicitTz
                      );
                      if (prepared.realExt !== effectiveExt) {
                        effectiveExt = prepared.realExt;
                        overrideExt = prepared.realExt;
                      }
                      if (prepared.exifPatched && prepared.sha1Hex !== null && prepared.fileSize > 0) {
                        dl = new DownloadedFileResult(
                          prepared.filePath,
                          prepared.sha1Hex,
                          prepared.fileSize,
                          true,
                          dl.downloadMs,
                          dl.verifyMs
                        );
                      } else if (prepared.filePath !== dl.filePath) {
                        dl = new DownloadedFileResult(
                          prepared.filePath,
                          dl.sha1Hex,
                          dl.fileSize,
                          dl.exifPatched,
                          dl.downloadMs,
                          dl.verifyMs
                        );
                      }
                    }

                    if (
                      settings.convertHdrHeicToSdrJpg &&
                      !isVideo &&
                      (effectiveExt === 'heic' || effectiveExt === 'heif')
                    ) {
                      const sdrJpgPath: string = `${dlDir}/${asset.immich_asset_id}_sdr.jpg`;
                      const converted: HdrHeicConvertResult | null = await this.gallery.convertHdrHeicIfNeeded(
                        dl.filePath,
                        sdrJpgPath,
                        asset.canonical_taken_at,
                        asset.tz_offset_seconds,
                        async (): Promise<ArrayBuffer | null> => {
                          return await api.fetchThumbnailBytes(asset.immich_asset_id, 'preview');
                        },
                        async (): Promise<ArrayBuffer | null> => {
                          return await api.downloadHeicCompatJpgBytes(
                            asset.immich_asset_id,
                            settings.patchExifForNonExifImages
                          );
                        },
                        explicitTz
                      );
                      if (converted !== null) {
                        safeDeleteFile(dl.filePath);
                        dl = new DownloadedFileResult(
                          converted.filePath,
                          converted.sha1Hex,
                          converted.fileSize,
                          true,
                          dl.downloadMs,
                          dl.verifyMs
                        );
                        overrideExt = 'jpg';
                        hdrConverted = true;
                        hdrFallbackUsed = converted.usedServerFallback;
                      }
                    }

                    // If this image is a Live/Motion Photo, fetch the coordinator-remuxed faststart MP4
                    const liveVidId: string = (asset.live_photo_video_id !== undefined && asset.live_photo_video_id !== null)
                      ? asset.live_photo_video_id.trim()
                      : '';
                    if (!isVideo && liveVidId.length > 0) {
                      const lvTarget: string = `${dlDir}/${asset.immich_asset_id}_live.mp4`;
                      await this.withRetry(settings.maxRetries, '下载动态视频', onLog, async () => {
                        const ok: boolean = await api.downloadLiveVideoToFile(liveVidId, lvTarget,
                          (delta: number) => speedTracker.add(delta));
                        if (!ok) throw new Error('伴生视频下载失败');
                        return ok;
                      });
                      liveVideoPath = lvTarget;
                    }

                    return {
                      asset: asset,
                      result: dl,
                      errorMsg: null,
                      cancelled: false,
                      overrideExt: overrideExt,
                      hdrConverted: hdrConverted,
                      hdrFallbackUsed: hdrFallbackUsed,
                      liveVideoPath: liveVideoPath
                    };
                  } catch (err) {
                    if (liveVideoPath !== null) {
                      safeDeleteFile(liveVideoPath);
                    }
                    if (err instanceof SyncCancelledError) {
                      return {
                        asset: asset,
                        result: null,
                        errorMsg: null,
                        cancelled: true,
                        overrideExt: null,
                        hdrConverted: false,
                        hdrFallbackUsed: false,
                        liveVideoPath: null
                      };
                    }
                    return {
                      asset: asset,
                      result: null,
                      errorMsg: toErrorMessage(err as Object),
                      cancelled: false,
                      overrideExt: null,
                      hdrConverted: false,
                      hdrFallbackUsed: false,
                      liveVideoPath: null
                    };
                  }
                });
              });

              pendingDownloads = downloadTasks;
              // Prefetch next batch metadata while current batch downloads & writes
              if (batch.has_more) {
                const nextTs: number | null = batch.next_cursor_taken_at;
                const nextId: string | null = batch.next_cursor_asset_id;
                prefetchedBatchPromise = api.pullBatch(
                  settings.deviceId.trim(),
                  batchSize,
                  nextTs,
                  nextId,
                  selectedAlbumsForApi,
                  'ASC'
                ).catch((): PullBatchResponse | null => null);
              } else {
                prefetchedBatchPromise = null;
              }

              for (let i: number = 0; i < downloadTasks.length; i++) {
                await gate('流水线拉取中', pulledCount, pullTotal, flushAllBeforeStop);
                const outcome: DownloadTaskOutcome = await downloadTasks[i];
                if (outcome.cancelled) {
                  if (outcome.liveVideoPath !== null) {
                    safeDeleteFile(outcome.liveVideoPath);
                  }
                  throw new SyncCancelledError();
                }
                const asset: PullAssetItemDto = outcome.asset;
                const dl: DownloadedFileResult | null = outcome.result;
                if (dl === null) {
                  if (outcome.liveVideoPath !== null) {
                    safeDeleteFile(outcome.liveVideoPath);
                  }
                  const errMsg: string = outcome.errorMsg || '下载/校验失败';
                  failedList.push(new FailedSyncItem('拉取', asset.original_filename, errMsg));
                  onLog(`❌ 拉取跳过（已防坏图落盘）：${asset.original_filename} - ${errMsg}`);
                  continue;
                }

                try {
                  const tInsStart: number = Date.now();
                  const inserted: InsertedAssetResult = await this.gallery.insertPulledAsset(
                    asset,
                    dl.filePath,
                    settings.defaultUnassignedAlbum,
                    true,
                    outcome.overrideExt,
                    outcome.liveVideoPath
                  );
                  sumInsertMs += (Date.now() - tInsStart);
                  sumNetMs += dl.downloadMs;
                  sumVerifyMs += dl.verifyMs;
                  batchBytes += dl.fileSize;
                  batchInserted++;
                  if (inserted.movingPhotoCreated) {
                    batchMovingPhotos++;
                  }
                  if (outcome.hdrConverted) {
                    batchHdrConverted++;
                    if (outcome.hdrFallbackUsed) {
                      batchHdrFallback++;
                    }
                  }

                  if (inserted.addedToAlbumName !== null && inserted.createdAsset !== null) {
                    let list: photoAccessHelper.PhotoAsset[] | undefined =
                      pendingAlbumAssets.get(inserted.addedToAlbumName);
                    if (list === undefined) {
                      list = [];
                      pendingAlbumAssets.set(inserted.addedToAlbumName, list);
                    }
                    list.push(inserted.createdAsset);
                    pendingAlbumCount++;
                    if (pendingAlbumCount >= 25) {
                      batchAlbumMs += await flushAlbumLinks();
                    }
                  }

                  ackBuffer.push({
                    immich_asset_id: asset.immich_asset_id,
                    local_id: inserted.localId,
                    local_sha1: dl.sha1Hex,
                    file_size: dl.fileSize,
                    modified_at: inserted.actualModifiedAtSeconds,
                    exif_patched: dl.exifPatched
                  });
                  lastAckedTakenAt = asset.canonical_taken_at;
                  lastAckedAssetId = asset.immich_asset_id;
                  pulledCount++;
                  emitProgress('流水线拉取中', pulledCount, Math.max(pullTotal, pulledCount));

                  if (ackBuffer.length >= 30) {
                    scheduleAckFlush();
                  }
                } catch (err) {
                  const msg: string = toErrorMessage(err as Object);
                  failedList.push(new FailedSyncItem('写盘', asset.original_filename, msg));
                  onLog(`❌ 写入系统图库失败：${asset.original_filename} - ${msg}`);
                } finally {
                  safeDeleteFile(dl.filePath);
                  if (outcome.liveVideoPath !== null) {
                    safeDeleteFile(outcome.liveVideoPath);
                  }
                }
              }

              batchAlbumMs += await flushAlbumLinks();
              scheduleAckFlush();
              cursorTakenAt = batch.next_cursor_taken_at;
              cursorAssetId = batch.next_cursor_asset_id;

              const batchElapsedSec: number = Math.max(0.05, (Date.now() - batchStartMs) / 1000.0);
              const batchSpeedBps: number = batchBytes / batchElapsedSec;
              const denom: number = Math.max(1, batchInserted);
              const avgNet: number = Math.round(sumNetMs / denom);
              const avgVerify: number = Math.round(sumVerifyMs / denom);
              const avgInsert: number = Math.round(sumInsertMs / denom);
              const localConv: number = batchHdrConverted - batchHdrFallback;
              const hdrNote: string = batchHdrConverted > 0
                ? ` · HEIC防黑屏转JPG ${batchHdrConverted}项(本地${localConv}/云端兜底${batchHdrFallback})`
                : '';
              const liveNote: string = batchMovingPhotos > 0
                ? ` · 实况动态照片 ${batchMovingPhotos}项`
                : '';
              onLog(
                `✓ 已升序落盘 ${batchInserted} 项（累计 ${pulledCount}）· ` +
                `均速 ${formatBytes(batchSpeedBps)}/s${hdrNote}${liveNote} · 单项均值: 下载 ${avgNet}ms / 校验 ${avgVerify}ms / 入库 ${avgInsert}ms / 归册 ${batchAlbumMs}ms`
              );

              if (!batch.has_more) {
                break;
              }
            }
          } finally {
            for (let i: number = 0; i < pendingDownloads.length; i++) {
              try { await pendingDownloads[i]; } catch (_) { /* cancellation */ }
            }
            if (prefetchedBatchPromise !== null) await prefetchedBatchPromise;
            await flushAllBeforeStop();
            cleanDirectoryFiles(dlDir);
          }
        }
      } else {
        onLog('⏭️ 已按选择跳过拉取阶段');
      }

      speedTracker.resetSpeed();
      const failCount: number = failedList.length;
      const summary: string =
        `🎉 同步完成！上传 ${uploadedCount} / 秒传 ${linkedCount} / 拉取 ${pulledCount} / 留存 ${archivedCount}` +
        (failCount > 0 ? ` / 失败 ${failCount}（已跳过保护）` : '');
      onLog(summary);
      emitProgress(summary, pulledCount + uploadedCount, pulledCount + uploadedCount, SyncRunState.COMPLETED, true);
    } catch (err) {
      speedTracker.resetSpeed();
      if (err instanceof SyncCancelledError) {
        onLog('🛑 同步已手动停止（已落盘项均已安全确认）');
        emitProgress('已停止（已完成项已安全保存）', state.current, state.total, SyncRunState.CANCELLED, true);
      } else {
        const msg: string = toErrorMessage(err as Object);
        onLog(`❌ 同步出错：${msg}`);
        emitProgress(`同步出错：${msg}`, state.current, state.total, SyncRunState.FAILED, true);
      }
    } finally {
      api.close();
    }
  }

  /**
   * Reconciles cloud Immich album assignments onto already-synced HarmonyOS local assets.
   * Refreshes coordinator Immich index (best-effort), matches each synced asset's cloud album_name
   * against existing HarmonyOS User Albums, skips assets already in that album, and batches addAssets().
   */
  async reconcileCloudAlbums(
    settings: SyncSettings,
    onProgress: (p: SyncProgress) => void,
    onLog: (msg: string) => void
  ): Promise<void> {
    const api: CoordinatorApi = new CoordinatorApi(settings.serverUrl, settings.syncToken);
    const prog: SyncProgress = new SyncProgress();
    prog.runState = SyncRunState.RUNNING;

    const emit = (phase: string, current: number, total: number, runState: SyncRunState = SyncRunState.RUNNING): void => {
      prog.runState = runState;
      prog.phase = phase;
      prog.current = current;
      prog.total = total;
      onProgress(prog.clone());
    };

    try {
      emit('刷新 Immich 云端相册索引...', 0, 0);
      onLog('📁 开始同步云端相册归属（先刷新 Immich 最新相册映射）...');
      try {
        await api.bootstrapImmich();
      } catch (bootErr) {
        onLog(`ℹ️ 刷新最新 Immich 索引失败（将使用协调服务现有索引继续）：${toErrorMessage(bootErr as Object)}`);
      }

      emit('查询已同步资产的云端相册...', 0, 0);
      const tsResp: DeviceTimestampsResponse = await api.getDeviceTimestamps(settings.deviceId.trim());
      const items: DeviceTimestampItemDto[] = tsResp.items || [];
      if (items.length === 0) {
        const emptyMsg: string = 'ℹ️ 当前设备尚无已同步资产记录，请先执行一次双向同步';
        onLog(emptyMsg);
        emit(emptyMsg, 0, 0, SyncRunState.COMPLETED);
        return;
      }

      emit('扫描本机图库与用户相册...', 0, items.length);
      await this.gallery.refreshUserAlbumCache();
      const localItems: LocalMediaItem[] = await this.gallery.scanAllMedia();
      const localById: Map<string, LocalMediaItem> = new Map<string, LocalMediaItem>();
      for (let i: number = 0; i < localItems.length; i++) {
        localById.set(localItems[i].localId, localItems[i]);
      }

      const candidatesByAlbum: Map<string, LocalMediaItem[]> = new Map<string, LocalMediaItem[]>();
      const seenPerAlbum: Map<string, Set<string>> = new Map<string, Set<string>>();
      const missingAlbumNames: Set<string> = new Set<string>();
      let noAlbumCount: number = 0;
      let missingLocalCount: number = 0;
      let missingUserAlbumAssets: number = 0;

      for (let i: number = 0; i < items.length; i++) {
        const it: DeviceTimestampItemDto = items[i];
        const rawAlbum: string = (it.album_name !== undefined && it.album_name !== null)
          ? it.album_name.trim()
          : '';
        if (rawAlbum.length === 0) {
          noAlbumCount++;
          continue;
        }
        const matchedAlbum: string | null = this.gallery.resolveMatchedUserAlbum(rawAlbum);
        if (matchedAlbum === null) {
          missingAlbumNames.add(rawAlbum);
          missingUserAlbumAssets++;
          continue;
        }
        const local: LocalMediaItem | undefined = localById.get(it.local_id);
        if (local === undefined || local.photoAsset === null) {
          missingLocalCount++;
          continue;
        }
        let seenSet: Set<string> | undefined = seenPerAlbum.get(matchedAlbum);
        if (seenSet === undefined) {
          seenSet = new Set<string>();
          seenPerAlbum.set(matchedAlbum, seenSet);
        }
        if (seenSet.has(local.uri)) {
          continue;
        }
        seenSet.add(local.uri);
        let list: LocalMediaItem[] | undefined = candidatesByAlbum.get(matchedAlbum);
        if (list === undefined) {
          list = [];
          candidatesByAlbum.set(matchedAlbum, list);
        }
        list.push(local);
      }

      const albumList: string[] = [];
      candidatesByAlbum.forEach((_vals: LocalMediaItem[], key: string) => {
        albumList.push(key);
      });

      let newlyLinked: number = 0;
      let alreadyLinked: number = 0;
      let processedAlbums: number = 0;

      for (let a: number = 0; a < albumList.length; a++) {
        const albName: string = albumList[a];
        const candidates: LocalMediaItem[] = candidatesByAlbum.get(albName) || [];
        processedAlbums++;
        emit(`正在核对相册「${albName}」(${processedAlbums}/${albumList.length})...`, processedAlbums, albumList.length);

        const existingUris: Set<string> = await this.gallery.listUserAlbumAssetUris(albName);
        const toAdd: photoAccessHelper.PhotoAsset[] = [];
        for (let j: number = 0; j < candidates.length; j++) {
          const item: LocalMediaItem = candidates[j];
          if (existingUris.has(item.uri)) {
            alreadyLinked++;
          } else if (item.photoAsset !== null) {
            toAdd.push(item.photoAsset);
          }
        }

        const chunkSize: number = 100;
        let albumAdded: number = 0;
        for (let offset: number = 0; offset < toAdd.length; offset += chunkSize) {
          const chunk: photoAccessHelper.PhotoAsset[] = toAdd.slice(offset, offset + chunkSize);
          albumAdded += await this.gallery.addAssetsToUserAlbumBatch(albName, chunk);
        }
        newlyLinked += albumAdded;
        if (albumAdded > 0) {
          onLog(`📁 相册「${albName}」新增归入 ${albumAdded} 项`);
        }
      }

      if (missingAlbumNames.size > 0) {
        const missingArr: string[] = [];
        missingAlbumNames.forEach((name: string) => {
          missingArr.push(name);
        });
        onLog(
          `⚠️ 本机尚未创建以下同名用户相册（涉及 ${missingUserAlbumAssets} 项）：${missingArr.join('、')}。` +
          `鸿蒙系统禁止三方应用新建相册，请先在华为图库手动新建同名相册后再次点击「同步云端相册归属」。`
        );
      }

      const summary: string =
        `✅ 云端相册归属核对完成：新增归册 ${newlyLinked} 项 / 已在相册 ${alreadyLinked} 项` +
        (missingUserAlbumAssets > 0 ? ` / 缺本机相册跳过 ${missingUserAlbumAssets} 项` : '') +
        (missingLocalCount > 0 ? ` / 本机未找到 ${missingLocalCount} 项` : '') +
        (noAlbumCount > 0 ? ` / 云端未分册 ${noAlbumCount} 项` : '');
      onLog(summary);
      emit(summary, albumList.length, albumList.length, SyncRunState.COMPLETED);
    } catch (err) {
      const msg: string = toErrorMessage(err as Object);
      onLog(`❌ 同步云端相册归属失败：${msg}`);
      emit(`同步云端相册归属失败：${msg}`, prog.current, prog.total, SyncRunState.FAILED);
    } finally {
      api.close();
    }
  }
}
