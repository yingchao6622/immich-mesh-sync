import { BusinessError } from '@kit.BasicServicesKit';

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return '0 B';
  }
  const kb: number = 1024;
  const mb: number = kb * 1024;
  const gb: number = mb * 1024;
  if (bytes >= gb) {
    return `${(bytes / gb).toFixed(2)} GB`;
  }
  if (bytes >= mb) {
    return `${(bytes / mb).toFixed(1)} MB`;
  }
  if (bytes >= kb) {
    return `${(bytes / kb).toFixed(1)} KB`;
  }
  return `${Math.floor(bytes)} B`;
}

export function formatSpeed(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) {
    return '0 B/s';
  }
  return `${formatBytes(bytesPerSec)}/s`;
}

function pad2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

export function formatTimestamp(epochSeconds: number): string {
  if (!Number.isFinite(epochSeconds) || epochSeconds <= 0) {
    return '未知时间';
  }
  const d: Date = new Date(epochSeconds * 1000);
  const y: number = d.getFullYear();
  const m: string = pad2(d.getMonth() + 1);
  const day: string = pad2(d.getDate());
  const hh: string = pad2(d.getHours());
  const mm: string = pad2(d.getMinutes());
  const ss: string = pad2(d.getSeconds());
  return `${y}-${m}-${day} ${hh}:${mm}:${ss}`;
}

export function formatLogTime(date: Date = new Date()): string {
  return `${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
}

export function resolveDisplayAlbumName(albumName: string | null | undefined, defaultAlbum: string): string {
  if (albumName !== null && albumName !== undefined) {
    const trimmed: string = albumName.trim();
    if (trimmed.length > 0) {
      return trimmed;
    }
  }
  const fallback: string = defaultAlbum.trim();
  return fallback.length > 0 ? `${fallback}（未分类）` : '未分类相册';
}

export function sanitizeExtension(filename: string, mimeType: string, isVideo: boolean): string {
  const dotIdx: number = filename.lastIndexOf('.');
  if (dotIdx > 0 && dotIdx < filename.length - 1) {
    let rawExt: string = filename.substring(dotIdx + 1).toLowerCase().replace(/[^a-z0-9]/g, '');
    if (rawExt === 'jpeg' || rawExt === 'jfif') {
      rawExt = 'jpg';
    } else if (rawExt === 'heif') {
      rawExt = 'heic';
    }
    if (isVideo) {
      if (
        rawExt === 'mp4' || rawExt === 'mov' || rawExt === 'mkv' ||
        rawExt === 'webm' || rawExt === '3gp' || rawExt === 'ts' ||
        rawExt === 'avi' || rawExt === 'm4v'
      ) {
        return rawExt;
      }
    } else {
      if (
        rawExt === 'jpg' || rawExt === 'png' || rawExt === 'heic' ||
        rawExt === 'webp' || rawExt === 'gif' || rawExt === 'bmp' ||
        rawExt === 'dng' || rawExt === 'raw' || rawExt === 'tif' || rawExt === 'tiff'
      ) {
        return rawExt;
      }
    }
  }
  const lowerMime: string = mimeType.toLowerCase();
  if (lowerMime.includes('png')) {
    return 'png';
  }
  if (lowerMime.includes('webp')) {
    return 'webp';
  }
  if (lowerMime.includes('heic') || lowerMime.includes('heif')) {
    return 'heic';
  }
  if (lowerMime.includes('gif')) {
    return 'gif';
  }
  if (lowerMime.includes('quicktime') || lowerMime.includes('mov')) {
    return 'mov';
  }
  if (lowerMime.includes('mp4') || isVideo) {
    return 'mp4';
  }
  return 'jpg';
}

/**
 * Sanitizes filename stem into a valid HarmonyOS MediaLibrary CreateOptions.title.
 * HarmonyOS strictly forbids: . .. \ / : * ? " ' ` < > | { } [ ]
 */
export function extractBaseTitle(filename: string): string {
  const slashIdx: number = Math.max(filename.lastIndexOf('/'), filename.lastIndexOf('\\'));
  const base: string = slashIdx >= 0 ? filename.substring(slashIdx + 1) : filename;
  const dotIdx: number = base.lastIndexOf('.');
  const rawTitle: string = dotIdx > 0 ? base.substring(0, dotIdx) : base;
  const cleaned: string = rawTitle
    .replace(/[\x00-\x1f.\\/:*?"'`<>|{}\[\]]/g, '_')
    .replace(/_+/g, '_')
    .replace(/^_+|_+$/g, '')
    .trim();
  return cleaned.length > 0 ? cleaned.substring(0, 80) : `immich_${Date.now()}`;
}

export function guessMimeType(filename: string, isVideo: boolean): string {
  const ext: string = sanitizeExtension(filename, '', isVideo);
  if (isVideo) {
    if (ext === 'mov') {
      return 'video/quicktime';
    }
    if (ext === 'mkv') {
      return 'video/x-matroska';
    }
    if (ext === 'webm') {
      return 'video/webm';
    }
    return 'video/mp4';
  }
  if (ext === 'png') {
    return 'image/png';
  }
  if (ext === 'webp') {
    return 'image/webp';
  }
  if (ext === 'heic' || ext === 'heif') {
    return 'image/heic';
  }
  if (ext === 'gif') {
    return 'image/gif';
  }
  return 'image/jpeg';
}

export function normalizeEpochSeconds(raw: number): number {
  if (!Number.isFinite(raw) || raw <= 0) {
    return 0;
  }
  if (raw > 100000000000) {
    return Math.floor(raw / 1000);
  }
  return Math.floor(raw);
}

export function toErrorMessage(err: Object | Error | BusinessError | string | null | undefined): string {
  if (err === null || err === undefined) {
    return '未知错误';
  }
  if (typeof err === 'string') {
    return err;
  }
  if (err instanceof Error) {
    return err.message || err.name;
  }
  const bErr: BusinessError = err as BusinessError;
  if (bErr.message !== undefined && bErr.code !== undefined) {
    return `[${bErr.code}] ${bErr.message}`;
  }
  if (bErr.message !== undefined) {
    return String(bErr.message);
  }
  return String(err);
}

export function clampInt(value: number, min: number, max: number): number {
  const n: number = Math.round(value);
  if (n < min) {
    return min;
  }
  if (n > max) {
    return max;
  }
  return n;
}
