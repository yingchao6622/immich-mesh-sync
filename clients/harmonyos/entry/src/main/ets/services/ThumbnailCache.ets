import { common } from '@kit.AbilityKit';
import { fileIo } from '@kit.CoreFileKit';
import { image } from '@kit.ImageKit';
import { CoordinatorApi } from './CoordinatorApi';

const MAX_MEMORY_ENTRIES: number = 120;
const MAX_CONCURRENT_LOADS: number = 6;

const MAX_DISK_CACHE_BYTES: number = 512 * 1024 * 1024;
const TRIM_TARGET_DISK_BYTES: number = 400 * 1024 * 1024;
const TRIM_CHECK_INTERVAL: number = 25;

class DiskThumbEntry {
  path: string;
  size: number;
  mtime: number;

  constructor(path: string, size: number, mtime: number) {
    this.path = path;
    this.size = size;
    this.mtime = mtime;
  }
}

export class ThumbnailCache {
  private context: common.UIAbilityContext;
  private api: CoordinatorApi;
  private memCache: Map<string, image.PixelMap> = new Map<string, image.PixelMap>();
  private inFlight: Map<string, Promise<image.PixelMap | null>> = new Map<string, Promise<image.PixelMap | null>>();
  private thumbDir: string;
  private activeLoads: number = 0;
  private waitQueue: (() => void)[] = [];
  private writesSinceTrim: number = 0;
  private isTrimming: boolean = false;

  constructor(context: common.UIAbilityContext, api: CoordinatorApi) {
    this.context = context;
    this.api = api;
    this.thumbDir = `${context.cacheDir}/thumb_cache`;
    try {
      if (!fileIo.accessSync(this.thumbDir)) {
        fileIo.mkdirSync(this.thumbDir);
      }
    } catch (_) {
      // ignore
    }
  }

  private async acquireSlot(): Promise<void> {
    if (this.activeLoads < MAX_CONCURRENT_LOADS) {
      this.activeLoads++;
      return;
    }
    await new Promise<void>((resolve: () => void) => {
      this.waitQueue.push(resolve);
    });
    this.activeLoads++;
  }

  private releaseSlot(): void {
    this.activeLoads = Math.max(0, this.activeLoads - 1);
    const next: (() => void) | undefined = this.waitQueue.shift();
    if (next !== undefined) {
      next();
    }
  }

  private maybeTrimDiskCache(): void {
    this.writesSinceTrim++;
    if (this.writesSinceTrim < TRIM_CHECK_INTERVAL || this.isTrimming) {
      return;
    }
    this.writesSinceTrim = 0;
    this.isTrimming = true;
    try {
      const names: string[] = fileIo.listFileSync(this.thumbDir);
      const entries: DiskThumbEntry[] = [];
      let totalBytes: number = 0;
      for (let i: number = 0; i < names.length; i++) {
        const fullPath: string = `${this.thumbDir}/${names[i]}`;
        try {
          const st: fileIo.Stat = fileIo.statSync(fullPath);
          if (st.isFile()) {
            totalBytes += st.size;
            entries.push(new DiskThumbEntry(fullPath, st.size, st.mtime));
          }
        } catch (_) {
          // ignore entry racing with delete
        }
      }
      if (totalBytes <= MAX_DISK_CACHE_BYTES) {
        return;
      }
      entries.sort((a: DiskThumbEntry, b: DiskThumbEntry) => a.mtime - b.mtime);
      for (let i: number = 0; i < entries.length; i++) {
        if (totalBytes <= TRIM_TARGET_DISK_BYTES) {
          break;
        }
        try {
          fileIo.unlinkSync(entries[i].path);
          totalBytes -= entries[i].size;
        } catch (_) {
          // ignore unlink error
        }
      }
    } catch (_) {
      // ignore trim failure
    } finally {
      this.isTrimming = false;
    }
  }

  private diskPath(assetId: string, size: string): string {
    const safeId: string = assetId.replace(/[^a-zA-Z0-9_-]/g, '_');
    const cleanSize: string = size === 'preview' ? 'preview' : 'thumbnail';
    return `${this.thumbDir}/${safeId}_${cleanSize}.bin`;
  }

  private putMemory(key: string, pm: image.PixelMap): void {
    if (this.memCache.has(key)) {
      this.memCache.delete(key);
    }
    this.memCache.set(key, pm);
    // Evict oldest keys without calling .release() so on-screen Image() nodes never SIGSEGV;
    // ArkTS GC will safely release unreferenced PixelMaps once detached from UI.
    while (this.memCache.size > MAX_MEMORY_ENTRIES) {
      const iterResult = this.memCache.keys().next();
      if (iterResult.done) {
        break;
      }
      this.memCache.delete(iterResult.value);
    }
  }

  private async decodeBytes(buf: ArrayBuffer): Promise<image.PixelMap | null> {
    let source: image.ImageSource | null = null;
    try {
      source = image.createImageSource(buf);
      return await source.createPixelMap();
    } catch (_) {
      return null;
    } finally {
      if (source !== null) {
        source.release().catch(() => {});
      }
    }
  }

  async getRemoteThumbnail(assetId: string, size: string = 'thumbnail'): Promise<image.PixelMap | null> {
    if (!assetId || assetId.length === 0) {
      return null;
    }
    const cleanSize: string = size === 'preview' ? 'preview' : 'thumbnail';
    const key: string = `${assetId}:${cleanSize}`;

    const cached: image.PixelMap | undefined = this.memCache.get(key);
    if (cached !== undefined) {
      return cached;
    }

    const existingPromise: Promise<image.PixelMap | null> | undefined = this.inFlight.get(key);
    if (existingPromise !== undefined) {
      return await existingPromise;
    }

    const loader: Promise<image.PixelMap | null> = this.loadWithSlot(assetId, cleanSize, key);
    this.inFlight.set(key, loader);
    try {
      return await loader;
    } catch (_) {
      return null;
    } finally {
      this.inFlight.delete(key);
    }
  }

  private async loadWithSlot(assetId: string, cleanSize: string, key: string): Promise<image.PixelMap | null> {
    await this.acquireSlot();
    try {
      return await this.loadRemoteInternal(assetId, cleanSize, key);
    } finally {
      this.releaseSlot();
    }
  }

  private async loadRemoteInternal(assetId: string, cleanSize: string, key: string): Promise<image.PixelMap | null> {
    const path: string = this.diskPath(assetId, cleanSize);

    // 1. Try disk cache first
    try {
      if (fileIo.accessSync(path)) {
        const stat: fileIo.Stat = fileIo.statSync(path);
        if (stat.size > 0 && stat.size < 20 * 1024 * 1024) {
          const f: fileIo.File = fileIo.openSync(path, fileIo.OpenMode.READ_ONLY);
          try {
            const buf: ArrayBuffer = new ArrayBuffer(stat.size);
            fileIo.readSync(f.fd, buf);
            const pm: image.PixelMap | null = await this.decodeBytes(buf);
            if (pm !== null) {
              this.putMemory(key, pm);
              return pm;
            }
          } finally {
            fileIo.closeSync(f);
          }
        }
      }
    } catch (_) {
      // ignore disk cache miss
    }

    // 2. Fetch from coordinator thumbnail proxy
    const bytes: ArrayBuffer | null = await this.api.fetchThumbnailBytes(assetId, cleanSize);
    if (bytes === null || bytes.byteLength <= 0) {
      return null;
    }

    try {
      const f: fileIo.File = fileIo.openSync(
        path,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC
      );
      try {
        fileIo.writeSync(f.fd, bytes, { length: bytes.byteLength });
      } finally {
        fileIo.closeSync(f);
      }
      this.maybeTrimDiskCache();
    } catch (_) {
      // ignore disk cache write failure
    }

    const pm: image.PixelMap | null = await this.decodeBytes(bytes);
    if (pm !== null) {
      this.putMemory(key, pm);
    }
    return pm;
  }

  clearMemory(): void {
    this.memCache.clear();
  }
}
