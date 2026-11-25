import { common } from '@kit.AbilityKit';
import { fileIo } from '@kit.CoreFileKit';
import { image } from '@kit.ImageKit';
import { CoordinatorApi } from './CoordinatorApi';

const MAX_MEMORY_ENTRIES: number = 96;

export class ThumbnailCache {
  private context: common.UIAbilityContext;
  private api: CoordinatorApi;
  private memCache: Map<string, image.PixelMap> = new Map<string, image.PixelMap>();
  private inFlight: Map<string, Promise<image.PixelMap | null>> = new Map<string, Promise<image.PixelMap | null>>();
  private thumbDir: string;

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
    while (this.memCache.size > MAX_MEMORY_ENTRIES) {
      const iterResult = this.memCache.keys().next();
      if (iterResult.done) {
        break;
      }
      const oldestKey: string = iterResult.value;
      const oldestPm: image.PixelMap | undefined = this.memCache.get(oldestKey);
      this.memCache.delete(oldestKey);
      if (oldestPm !== undefined) {
        oldestPm.release().catch(() => {});
      }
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

    const loader: Promise<image.PixelMap | null> = this.loadRemoteInternal(assetId, cleanSize, key);
    this.inFlight.set(key, loader);
    try {
      return await loader;
    } finally {
      this.inFlight.delete(key);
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
    this.memCache.forEach((pm: image.PixelMap) => {
      pm.release().catch(() => {});
    });
    this.memCache.clear();
  }
}
