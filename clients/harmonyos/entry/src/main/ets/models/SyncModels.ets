import { photoAccessHelper } from '@kit.MediaLibraryKit';

export const ALBUM_UNASSIGNED_KEY: string = '__UNASSIGNED__';

export function albumKeyOf(albumName: string | null | undefined): string {
  if (albumName === null || albumName === undefined) {
    return ALBUM_UNASSIGNED_KEY;
  }
  const trimmed: string = albumName.trim();
  return trimmed.length === 0 ? ALBUM_UNASSIGNED_KEY : trimmed;
}

export function albumNameFromKey(key: string): string | null {
  return key === ALBUM_UNASSIGNED_KEY ? null : key;
}

// --- Coordinator v1 Wire DTOs (exact snake_case match with server/src/models.rs) ---

export interface HealthResponse {
  status: string;
  immich_reachable: boolean;
  immich_version?: string | null;
  immich_uses_visibility_api?: boolean;
  retention_album_id?: string | null;
  tracked_assets?: number;
}

export interface BootstrapResponse {
  imported_or_updated: number;
  active_count: number;
  archived_count: number;
  pruned_count?: number;
}

export interface RegisterDeviceRequest {
  device_id: string;
  platform: string;
  device_name: string;
}

export interface RegisterDeviceResponse {
  device_id: string;
  platform: string;
  last_pull_taken_at: number;
  last_pull_asset_id: string;
  recommended_small_concurrency: number;
  recommended_large_concurrency: number;
  large_file_threshold_bytes: number;
}

export interface ManifestItemDto {
  local_id: string;
  file_size: number;
  modified_at: number;
  taken_at: number;
}

export interface ManifestRequest {
  scan_complete: boolean;
  device_id: string;
  available_storage_bytes: number;
  items: ManifestItemDto[];
}

export interface DeletedCandidateDto {
  local_id: string;
  immich_asset_id: string;
  original_filename: string;
  canonical_taken_at: number;
}

export interface PendingLocalCleanupDto {
  local_id: string;
  immich_asset_id: string;
  original_filename: string;
}

export interface PullAlbumSummaryDto {
  album_name: string | null;
  missing_count: number;
  missing_bytes: number;
  cover_asset_id?: string | null;
}

export interface PullSummaryDto {
  missing_count: number;
  missing_total_bytes: number;
  storage_sufficient: boolean;
  albums: PullAlbumSummaryDto[];
}

export interface ManifestResponse {
  manifest_id?: string | null;
  need_hash_local_ids: string[];
  deleted_candidates: DeletedCandidateDto[];
  requires_delete_confirm: boolean;
  delete_confirm_reason?: string | null;
  pending_local_cleanup: PendingLocalCleanupDto[];
  pull_summary: PullSummaryDto;
  restored_from_retention_count: number;
}

export interface ConfirmDeletesRequest {
  manifest_id?: string | null;
  device_id: string;
  local_ids: string[];
}

export interface ConfirmDeletesResponse {
  archived_count: number;
  retention_album_id: string;
}

export interface HashCheckItemDto {
  local_id: string;
  sha1: string;
  payload_sha1?: string;
  file_size: number;
  modified_at: number;
}

export interface CheckHashesRequest {
  device_id: string;
  items: HashCheckItemDto[];
}

export interface LinkedItemDto {
  local_id: string;
  immich_asset_id: string;
  global_status: string;
}

export interface CheckHashesResponse {
  linked: LinkedItemDto[];
  missing_local_ids: string[];
}

export interface UploadResponse {
  immich_asset_id: string;
  raw_sha1: string;
  canonical_taken_at: number;
  tz_offset_seconds: number;
  explicit_tz_offset_seconds?: number | null;
  exif_status: string;
  duplicate: boolean;
  live_photo_video_id?: string | null;
}

export interface PullAssetItemDto {
  immich_asset_id: string;
  raw_sha1: string;
  media_type: string;
  mime_type: string;
  original_filename: string;
  file_size: number;
  canonical_taken_at: number;
  tz_offset_seconds: number;
  explicit_tz_offset_seconds?: number | null;
  exif_status: string;
  album_name?: string | null;
  live_photo_video_id?: string | null;
}

export interface PullBatchResponse {
  items: PullAssetItemDto[];
  next_cursor_taken_at: number;
  next_cursor_asset_id: string;
  has_more: boolean;
}

export interface AckPulledItemDto {
  immich_asset_id: string;
  local_id: string;
  local_sha1: string;
  file_size: number;
  modified_at: number;
  exif_patched: boolean;
}

export interface AckPulledRequest {
  device_id: string;
  items: AckPulledItemDto[];
  cursor_taken_at: number | null;
  cursor_asset_id: string | null;
}

export interface AckPulledResponse {
  acknowledged: number;
  last_pull_taken_at: number;
  last_pull_asset_id: string;
}

export interface AckCleanedResponse {
  cleaned: number;
}

export interface DeviceTimestampItemDto {
  local_id: string;
  immich_asset_id: string;
  local_sha1: string;
  file_size: number;
  canonical_taken_at: number;
  media_type: string;
  mime_type: string;
  original_filename: string;
  album_name?: string | null;
}

export interface DeviceTimestampsResponse {
  items: DeviceTimestampItemDto[];
}

// --- Client Domain Models ---

export enum SyncRunState {
  IDLE = 'IDLE',
  SCANNING = 'SCANNING',
  RUNNING = 'RUNNING',
  PAUSING = 'PAUSING',
  PAUSED = 'PAUSED',
  COMPLETED = 'COMPLETED',
  CANCELLED = 'CANCELLED',
  FAILED = 'FAILED'
}

export function syncRunStateLabel(state: SyncRunState): string {
  switch (state) {
    case SyncRunState.IDLE:
      return '待机';
    case SyncRunState.SCANNING:
      return '扫描中';
    case SyncRunState.RUNNING:
      return '同步中';
    case SyncRunState.PAUSING:
      return '正在暂停';
    case SyncRunState.PAUSED:
      return '已暂停';
    case SyncRunState.COMPLETED:
      return '已完成';
    case SyncRunState.CANCELLED:
      return '已停止';
    case SyncRunState.FAILED:
      return '出错';
    default:
      return '待机';
  }
}

export class LocalMediaItem {
  localId: string = '';
  uri: string = '';
  displayName: string = '';
  mimeType: string = 'image/jpeg';
  mediaType: string = 'IMAGE';
  fileSize: number = 0;
  takenAtSeconds: number = 0;
  modifiedAtSeconds: number = 0;
  albumName: string | null = null;
  photoAsset: photoAccessHelper.PhotoAsset | null = null;
  isMovingPhoto: boolean = false;

  constructor(
    localId: string,
    uri: string,
    displayName: string,
    mimeType: string,
    mediaType: string,
    fileSize: number,
    takenAtSeconds: number,
    modifiedAtSeconds: number,
    albumName: string | null,
    photoAsset: photoAccessHelper.PhotoAsset | null,
    isMovingPhoto: boolean = false
  ) {
    this.localId = localId;
    this.uri = uri;
    this.displayName = displayName;
    this.mimeType = mimeType;
    this.mediaType = mediaType;
    this.fileSize = fileSize;
    this.takenAtSeconds = takenAtSeconds;
    this.modifiedAtSeconds = modifiedAtSeconds;
    this.albumName = albumName;
    this.photoAsset = photoAsset;
    this.isMovingPhoto = isMovingPhoto;
  }
}

export class LocalAlbumSummary {
  albumName: string | null = null;
  count: number = 0;
  totalBytes: number = 0;
  coverItem: LocalMediaItem | null = null;
  items: LocalMediaItem[] = [];

  constructor(
    albumName: string | null,
    count: number,
    totalBytes: number,
    coverItem: LocalMediaItem | null,
    items: LocalMediaItem[]
  ) {
    this.albumName = albumName;
    this.count = count;
    this.totalBytes = totalBytes;
    this.coverItem = coverItem;
    this.items = items;
  }
}

export class SyncSettings {
  serverUrl: string = 'http://192.168.1.100:8090';
  syncToken: string = '';
  deviceId: string = '';
  deviceName: string = 'HarmonyOS';
  hashConcurrency: number = 4;
  smallUploadConcurrency: number = 6;
  largeUploadConcurrency: number = 2;
  downloadConcurrency: number = 8;
  largeFileThresholdMb: number = 50;
  pullBatchSize: number = 100;
  maxRetries: number = 3;
  patchExifForNonExifImages: boolean = true;
  convertHdrHeicToSdrJpg: boolean = true;
  keepScreenOn: boolean = true;
  defaultUnassignedAlbum: string = 'Camera';
  syncAlbumsOnUpload: boolean = true;

  get largeFileThresholdBytes(): number {
    return this.largeFileThresholdMb * 1024 * 1024;
  }

  clone(): SyncSettings {
    const c: SyncSettings = new SyncSettings();
    c.serverUrl = this.serverUrl;
    c.syncToken = this.syncToken;
    c.deviceId = this.deviceId;
    c.deviceName = this.deviceName;
    c.hashConcurrency = this.hashConcurrency;
    c.smallUploadConcurrency = this.smallUploadConcurrency;
    c.largeUploadConcurrency = this.largeUploadConcurrency;
    c.downloadConcurrency = this.downloadConcurrency;
    c.largeFileThresholdMb = this.largeFileThresholdMb;
    c.pullBatchSize = this.pullBatchSize;
    c.maxRetries = this.maxRetries;
    c.patchExifForNonExifImages = this.patchExifForNonExifImages;
    c.convertHdrHeicToSdrJpg = this.convertHdrHeicToSdrJpg;
    c.keepScreenOn = this.keepScreenOn;
    c.defaultUnassignedAlbum = this.defaultUnassignedAlbum;
    c.syncAlbumsOnUpload = this.syncAlbumsOnUpload;
    return c;
  }
}

export class SyncOptions {
  enableUpload: boolean = true;
  enablePull: boolean = true;
  enableArchiveDeletes: boolean = true;
  /** null = pull all cloud albums; non-null = pull only selected album keys (ALBUM_UNASSIGNED_KEY for null). */
  selectedPullAlbumKeys: string[] | null = null;
  /** null = upload all local albums; non-null = upload only selected local album keys. */
  selectedUploadAlbumKeys: string[] | null = null;

  clone(): SyncOptions {
    const c: SyncOptions = new SyncOptions();
    c.enableUpload = this.enableUpload;
    c.enablePull = this.enablePull;
    c.enableArchiveDeletes = this.enableArchiveDeletes;
    c.selectedPullAlbumKeys = this.selectedPullAlbumKeys !== null ? this.selectedPullAlbumKeys.slice() : null;
    c.selectedUploadAlbumKeys = this.selectedUploadAlbumKeys !== null ? this.selectedUploadAlbumKeys.slice() : null;
    return c;
  }
}

export class SyncPlan {
  localItems: LocalMediaItem[] = [];
  localById: Map<string, LocalMediaItem> = new Map<string, LocalMediaItem>();
  availableStorageBytes: number = 0;
  manifest: ManifestResponse;
  uploadCandidates: LocalMediaItem[] = [];
  uploadCandidateBytes: number = 0;
  uploadAlbums: LocalAlbumSummary[] = [];
  pullPreviewItems: PullAssetItemDto[] = [];
  scannedAtMillis: number = Date.now();

  constructor(
    localItems: LocalMediaItem[],
    localById: Map<string, LocalMediaItem>,
    availableStorageBytes: number,
    manifest: ManifestResponse,
    uploadCandidates: LocalMediaItem[],
    uploadCandidateBytes: number,
    uploadAlbums: LocalAlbumSummary[],
    pullPreviewItems: PullAssetItemDto[]
  ) {
    this.localItems = localItems;
    this.localById = localById;
    this.availableStorageBytes = availableStorageBytes;
    this.manifest = manifest;
    this.uploadCandidates = uploadCandidates;
    this.uploadCandidateBytes = uploadCandidateBytes;
    this.uploadAlbums = uploadAlbums;
    this.pullPreviewItems = pullPreviewItems;
    this.scannedAtMillis = Date.now();
  }
}

export class FailedSyncItem {
  direction: string = '';
  filename: string = '';
  error: string = '';

  constructor(direction: string, filename: string, error: string) {
    this.direction = direction;
    this.filename = filename;
    this.error = error;
  }
}

export class SyncProgress {
  runState: SyncRunState = SyncRunState.IDLE;
  phase: string = '就绪';
  current: number = 0;
  total: number = 0;
  bytesTransferred: number = 0;
  speedBytesPerSec: number = 0;
  uploadedCount: number = 0;
  linkedCount: number = 0;
  pulledCount: number = 0;
  archivedCount: number = 0;
  failedItems: FailedSyncItem[] = [];

  clone(): SyncProgress {
    const c: SyncProgress = new SyncProgress();
    c.runState = this.runState;
    c.phase = this.phase;
    c.current = this.current;
    c.total = this.total;
    c.bytesTransferred = this.bytesTransferred;
    c.speedBytesPerSec = this.speedBytesPerSec;
    c.uploadedCount = this.uploadedCount;
    c.linkedCount = this.linkedCount;
    c.pulledCount = this.pulledCount;
    c.archivedCount = this.archivedCount;
    c.failedItems = this.failedItems.slice();
    return c;
  }
}

export class DownloadedFileResult {
  filePath: string = '';
  sha1Hex: string = '';
  fileSize: number = 0;
  exifPatched: boolean = false;
  downloadMs: number = 0;
  verifyMs: number = 0;

  constructor(
    filePath: string,
    sha1Hex: string,
    fileSize: number,
    exifPatched: boolean,
    downloadMs: number = 0,
    verifyMs: number = 0
  ) {
    this.filePath = filePath;
    this.sha1Hex = sha1Hex;
    this.fileSize = fileSize;
    this.exifPatched = exifPatched;
    this.downloadMs = downloadMs;
    this.verifyMs = verifyMs;
  }
}

export class InsertedAssetResult {
  localId: string = '';
  actualModifiedAtSeconds: number = 0;
  addedToAlbumName: string | null = null;
  createdAsset: photoAccessHelper.PhotoAsset | null = null;
  movingPhotoCreated: boolean = false;

  constructor(
    localId: string,
    actualModifiedAtSeconds: number,
    addedToAlbumName: string | null,
    createdAsset: photoAccessHelper.PhotoAsset | null = null,
    movingPhotoCreated: boolean = false
  ) {
    this.localId = localId;
    this.actualModifiedAtSeconds = actualModifiedAtSeconds;
    this.addedToAlbumName = addedToAlbumName;
    this.createdAsset = createdAsset;
    this.movingPhotoCreated = movingPhotoCreated;
  }
}

export class LogEntry {
  id: number = 0;
  timeText: string = '';
  message: string = '';

  constructor(id: number, timeText: string, message: string) {
    this.id = id;
    this.timeText = timeText;
    this.message = message;
  }
}
