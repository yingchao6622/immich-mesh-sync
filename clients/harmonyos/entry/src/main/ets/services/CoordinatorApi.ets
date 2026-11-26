import { http } from '@kit.NetworkKit';
import { fileIo } from '@kit.CoreFileKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { util } from '@kit.ArkTS';
import {
  AckCleanedResponse,
  AckPulledRequest,
  AckPulledResponse,
  BootstrapResponse,
  CheckHashesRequest,
  CheckHashesResponse,
  ConfirmDeletesRequest,
  ConfirmDeletesResponse,
  DeviceTimestampsResponse,
  DownloadedFileResult,
  HashCheckItemDto,
  HealthResponse,
  LocalMediaItem,
  ManifestRequest,
  ManifestResponse,
  PullBatchResponse,
  RegisterDeviceRequest,
  RegisterDeviceResponse,
  UploadResponse
} from '../models/SyncModels';
import { toErrorMessage } from '../utils/Formatters';

interface JsonRequestHeaders {
  'Authorization': string;
  'Content-Type': string;
  'Accept': string;
}

interface AuthOnlyHeaders {
  'Authorization': string;
}

interface MultipartHeaders {
  'Authorization': string;
  'Content-Type': string;
  'Accept': string;
}

function bytesToHex(bytes: Uint8Array): string {
  const hexChars: string = '0123456789abcdef';
  let out: string = '';
  for (let i: number = 0; i < bytes.length; i++) {
    const v: number = bytes[i];
    out += hexChars[(v >> 4) & 0x0f] + hexChars[v & 0x0f];
  }
  return out;
}

function getHeaderIgnoreCase(headersObj: Object, targetLower: string): string {
  const entries: [string, Object][] = Object.entries(headersObj);
  for (let i: number = 0; i < entries.length; i++) {
    const key: string = entries[i][0].toLowerCase();
    if (key === targetLower) {
      const val: Object = entries[i][1];
      if (Array.isArray(val) && val.length > 0) {
        return String(val[0]);
      }
      return String(val);
    }
  }
  return '';
}

function safeUnlink(filePath: string): void {
  try {
    if (fileIo.accessSync(filePath)) {
      fileIo.unlinkSync(filePath);
    }
  } catch (_) {
    // ignore cleanup error
  }
}

export class CoordinatorApi {
  private base: string;
  private token: string;

  constructor(baseUrl: string, token: string) {
    let trimmed: string = baseUrl.trim();
    while (trimmed.endsWith('/')) {
      trimmed = trimmed.substring(0, trimmed.length - 1);
    }
    this.base = trimmed;
    this.token = token.trim();
  }

  private jsonHeaders(): JsonRequestHeaders {
    return {
      'Authorization': `Bearer ${this.token}`,
      'Content-Type': 'application/json; charset=utf-8',
      'Accept': 'application/json'
    };
  }

  private authHeaders(): AuthOnlyHeaders {
    return {
      'Authorization': `Bearer ${this.token}`
    };
  }

  private multipartHeaders(): MultipartHeaders {
    return {
      'Authorization': `Bearer ${this.token}`,
      'Content-Type': 'multipart/form-data',
      'Accept': 'application/json'
    };
  }

  private async requestJson<T>(
    url: string,
    method: http.RequestMethod,
    bodyText: string | null,
    label: string,
    readTimeoutMs: number = 120000
  ): Promise<T> {
    const req: http.HttpRequest = http.createHttp();
    try {
      const options: http.HttpRequestOptions = {
        method: method,
        header: this.jsonHeaders(),
        expectDataType: http.HttpDataType.STRING,
        connectTimeout: 15000,
        readTimeout: readTimeoutMs,
        maxLimit: 100 * 1024 * 1024
      };
      if (bodyText !== null) {
        options.extraData = bodyText;
      }
      const resp: http.HttpResponse = await req.request(url, options);
      const text: string = typeof resp.result === 'string' ? resp.result : String(resp.result);
      if (resp.responseCode < 200 || resp.responseCode >= 300) {
        throw new Error(`${label} failed (${resp.responseCode}): ${text.substring(0, 300)}`);
      }
      return JSON.parse(text) as T;
    } finally {
      req.destroy();
    }
  }

  async healthCheck(): Promise<HealthResponse> {
    return await this.requestJson<HealthResponse>(
      `${this.base}/api/v1/health`,
      http.RequestMethod.GET,
      null,
      'healthCheck',
      20000
    );
  }

  async bootstrapImmich(): Promise<BootstrapResponse> {
    return await this.requestJson<BootstrapResponse>(
      `${this.base}/api/v1/admin/bootstrap-immich`,
      http.RequestMethod.POST,
      '{}',
      'bootstrapImmich',
      600000
    );
  }

  async registerDevice(req: RegisterDeviceRequest): Promise<RegisterDeviceResponse> {
    return await this.requestJson<RegisterDeviceResponse>(
      `${this.base}/api/v1/devices/register`,
      http.RequestMethod.POST,
      JSON.stringify(req),
      'registerDevice',
      30000
    );
  }

  async submitManifest(req: ManifestRequest): Promise<ManifestResponse> {
    return await this.requestJson<ManifestResponse>(
      `${this.base}/api/v1/sync/manifest`,
      http.RequestMethod.POST,
      JSON.stringify(req),
      'submitManifest',
      300000
    );
  }

  async confirmDeletes(deviceId: string, localIds: string[]): Promise<ConfirmDeletesResponse> {
    const payload: ConfirmDeletesRequest = {
      device_id: deviceId,
      local_ids: localIds
    };
    return await this.requestJson<ConfirmDeletesResponse>(
      `${this.base}/api/v1/sync/confirm-deletes`,
      http.RequestMethod.POST,
      JSON.stringify(payload),
      'confirmDeletes',
      180000
    );
  }

  async checkHashes(deviceId: string, items: HashCheckItemDto[]): Promise<CheckHashesResponse> {
    const payload: CheckHashesRequest = {
      device_id: deviceId,
      items: items
    };
    return await this.requestJson<CheckHashesResponse>(
      `${this.base}/api/v1/sync/check-hashes`,
      http.RequestMethod.POST,
      JSON.stringify(payload),
      'checkHashes',
      120000
    );
  }

  /**
   * Copies the media URI to a sandbox temp file in 256 KB chunks (O(1) RAM) so HarmonyOS
   * NetworkKit multipart filePath can stream multi-GB 4K videos natively without OOM.
   */
  async uploadStreaming(
    cacheDir: string,
    deviceId: string,
    item: LocalMediaItem,
    syncAlbumName: boolean,
    onBytesTransferred?: (delta: number) => void
  ): Promise<UploadResponse> {
    const tmpDir: string = `${cacheDir}/upload_tmp`;
    try {
      if (!fileIo.accessSync(tmpDir)) {
        fileIo.mkdirSync(tmpDir);
      }
    } catch (_) {
      // directory already exists
    }

    const tempId: string = util.generateRandomUUID(true).replace(/-/g, '').substring(0, 12);
    const tmpPath: string = `${tmpDir}/${tempId}.upload`;

    let srcFile: fileIo.File | null = null;
    let dstFile: fileIo.File | null = null;
    const req: http.HttpRequest = http.createHttp();

    try {
      srcFile = fileIo.openSync(item.uri, fileIo.OpenMode.READ_ONLY);
      dstFile = fileIo.openSync(
        tmpPath,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC
      );
      const buf: ArrayBuffer = new ArrayBuffer(256 * 1024);
      while (true) {
        const readLen: number = fileIo.readSync(srcFile.fd, buf);
        if (readLen <= 0) {
          break;
        }
        fileIo.writeSync(dstFile.fd, buf, { length: readLen });
      }
      fileIo.closeSync(srcFile);
      srcFile = null;
      fileIo.closeSync(dstFile);
      dstFile = null;

      const formParts: http.MultiFormData[] = [
        { name: 'device_id', contentType: 'text/plain', data: deviceId },
        { name: 'local_id', contentType: 'text/plain', data: item.localId },
        { name: 'original_filename', contentType: 'text/plain', data: item.displayName },
        { name: 'media_type', contentType: 'text/plain', data: item.mediaType },
        { name: 'taken_at', contentType: 'text/plain', data: String(item.takenAtSeconds) },
        { name: 'modified_at', contentType: 'text/plain', data: String(item.modifiedAtSeconds) }
      ];

      if (syncAlbumName && item.albumName !== null && item.albumName.trim().length > 0) {
        formParts.push({
          name: 'album_name',
          contentType: 'text/plain',
          data: item.albumName.trim()
        });
      }

      formParts.push({
        name: 'file',
        contentType: item.mimeType || 'application/octet-stream',
        filePath: tmpPath,
        remoteFileName: item.displayName
      });

      let lastSent: number = 0;
      if (onBytesTransferred !== undefined) {
        req.on('dataSendProgress', (progress: http.DataSendProgressInfo) => {
          const delta: number = progress.sendSize - lastSent;
          if (delta > 0) {
            lastSent = progress.sendSize;
            onBytesTransferred(delta);
          }
        });
      }

      const resp: http.HttpResponse = await req.request(`${this.base}/api/v1/sync/upload`, {
        method: http.RequestMethod.POST,
        header: this.multipartHeaders(),
        multiFormDataList: formParts,
        expectDataType: http.HttpDataType.STRING,
        connectTimeout: 20000,
        readTimeout: 600000,
        maxLimit: 10 * 1024 * 1024
      });

      const text: string = typeof resp.result === 'string' ? resp.result : String(resp.result);
      if (resp.responseCode < 200 || resp.responseCode >= 300) {
        throw new Error(`upload failed (${resp.responseCode}): ${text.substring(0, 300)}`);
      }
      if (onBytesTransferred !== undefined && item.fileSize > lastSent) {
        onBytesTransferred(item.fileSize - lastSent);
      }
      return JSON.parse(text) as UploadResponse;
    } finally {
      if (srcFile !== null) {
        try {
          fileIo.closeSync(srcFile);
        } catch (_) {
          // ignore
        }
      }
      if (dstFile !== null) {
        try {
          fileIo.closeSync(dstFile);
        } catch (_) {
          // ignore
        }
      }
      req.off('dataSendProgress');
      req.destroy();
      safeUnlink(tmpPath);
    }
  }

  async pullBatch(
    deviceId: string,
    limit: number = 100,
    cursorTakenAt: number | null = null,
    cursorAssetId: string | null = null,
    selectedAlbums: (string | null)[] | null = null,
    order: string | null = null
  ): Promise<PullBatchResponse> {
    let url: string = `${this.base}/api/v1/sync/pull-batch?device_id=${encodeURIComponent(deviceId)}&limit=${limit}`;
    if (cursorTakenAt !== null) {
      url += `&cursor_taken_at=${cursorTakenAt}`;
    }
    if (cursorAssetId !== null && cursorAssetId.length > 0) {
      url += `&cursor_asset_id=${encodeURIComponent(cursorAssetId)}`;
    }
    if (selectedAlbums !== null) {
      const albumsJson: string = JSON.stringify(selectedAlbums);
      url += `&albums_json=${encodeURIComponent(albumsJson)}`;
    }
    if (order !== null && order.trim().length > 0) {
      url += `&order=${encodeURIComponent(order.trim())}`;
    }
    return await this.requestJson<PullBatchResponse>(url, http.RequestMethod.GET, null, 'pullBatch', 120000);
  }

  async fetchThumbnailBytes(assetId: string, size: string = 'thumbnail'): Promise<ArrayBuffer | null> {
    const cleanSize: string = size === 'preview' ? 'preview' : 'thumbnail';
    const url: string = `${this.base}/api/v1/sync/thumbnail/${encodeURIComponent(assetId)}?size=${cleanSize}`;
    const req: http.HttpRequest = http.createHttp();
    try {
      const resp: http.HttpResponse = await req.request(url, {
        method: http.RequestMethod.GET,
        header: this.authHeaders(),
        expectDataType: http.HttpDataType.ARRAY_BUFFER,
        connectTimeout: 15000,
        readTimeout: 30000,
        maxLimit: 20 * 1024 * 1024
      });
      if (resp.responseCode < 200 || resp.responseCode >= 300) {
        return null;
      }
      if (resp.result instanceof ArrayBuffer) {
        return resp.result;
      }
      return null;
    } catch (_) {
      return null;
    } finally {
      req.destroy();
    }
  }

  /**
   * Streams download to [targetFilePath] using NetworkKit requestInStream with O(1) memory,
   * computes incremental SHA-1 via CryptoArchitectureKit, and enforces strict integrity checks:
   * 1. Non-zero bytes & Content-Length match when server provides it.
   * 2. SHA-1 equals expectedRawSha1 when x-exif-patched != true.
   * 3. Valid JPEG (FF D8 ... FF D9) or PNG (89 50 ...) framing when x-exif-patched == true.
   */
  async downloadToTempFile(
    assetId: string,
    patchExif: boolean,
    targetFilePath: string,
    expectedRawSha1: string | null = null,
    onBytesTransferred?: (delta: number) => void
  ): Promise<DownloadedFileResult> {
    const url: string = `${this.base}/api/v1/sync/download/${encodeURIComponent(assetId)}?patch_exif=${patchExif}`;
    const req: http.HttpRequest = http.createHttp();
    const md: cryptoFramework.Md = cryptoFramework.createMd('SHA1');

    let outFile: fileIo.File | null = null;
    let bytesWritten: number = 0;
    let expectedLen: number = -1;
    let exifPatched: boolean = false;
    let first0: number = -1;
    let first1: number = -1;
    let prevByte: number = -1;
    let lastByte: number = -1;
    let streamErrorMsg: string = '';
    let mdChain: Promise<void> = Promise.resolve();

    try {
      outFile = fileIo.openSync(
        targetFilePath,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC
      );

      req.on('headersReceive', (headerObj: Object) => {
        const patchedVal: string = getHeaderIgnoreCase(headerObj, 'x-exif-patched');
        exifPatched = patchedVal.toLowerCase() === 'true';
        const clVal: string = getHeaderIgnoreCase(headerObj, 'content-length');
        if (clVal.length > 0) {
          const parsed: number = Number(clVal);
          if (Number.isFinite(parsed) && parsed > 0) {
            expectedLen = parsed;
          }
        }
      });

      req.on('dataReceive', (chunk: ArrayBuffer) => {
        if (streamErrorMsg.length > 0 || chunk.byteLength <= 0 || outFile === null) {
          return;
        }
        try {
          const view: Uint8Array = new Uint8Array(chunk);
          const n: number = view.length;
          if (bytesWritten === 0 && n >= 1) {
            first0 = view[0];
          }
          if (bytesWritten === 0 && n >= 2) {
            first1 = view[1];
          }
          if (bytesWritten === 1 && first1 === -1) {
            first1 = view[0];
          }
          if (n >= 2) {
            prevByte = view[n - 2];
            lastByte = view[n - 1];
          } else {
            prevByte = lastByte;
            lastByte = view[0];
          }

          fileIo.writeSync(outFile.fd, chunk, { length: n });
          bytesWritten += n;

          // Copy chunk bytes for async SHA-1 update chain so buffer reuse never corrupts digest
          const copy: Uint8Array = new Uint8Array(n);
          copy.set(view);
          mdChain = mdChain.then(async () => {
            await md.update({ data: copy });
          });

          if (onBytesTransferred !== undefined) {
            onBytesTransferred(n);
          }
        } catch (err) {
          streamErrorMsg = toErrorMessage(err as Object);
        }
      });

      const responseCode: number = await req.requestInStream(url, {
        method: http.RequestMethod.GET,
        header: this.authHeaders(),
        connectTimeout: 20000,
        readTimeout: 600000
      });

      await mdChain;

      if (streamErrorMsg.length > 0) {
        throw new Error(streamErrorMsg);
      }
      if (responseCode < 200 || responseCode >= 300) {
        throw new Error(`download ${assetId} failed (HTTP ${responseCode})`);
      }

      fileIo.fsyncSync(outFile.fd);
      fileIo.closeSync(outFile);
      outFile = null;

      if (bytesWritten <= 0) {
        throw new Error(`Downloaded 0 bytes for ${assetId}`);
      }
      if (expectedLen > 0 && bytesWritten !== expectedLen) {
        throw new Error(
          `Truncated download for ${assetId}: expected ${expectedLen} bytes, got ${bytesWritten}`
        );
      }

      const digestBlob: cryptoFramework.DataBlob = await md.digest();
      const sha1Hex: string = bytesToHex(digestBlob.data);

      if (
        !exifPatched &&
        expectedRawSha1 !== null &&
        expectedRawSha1.trim().length > 0 &&
        sha1Hex.toLowerCase() !== expectedRawSha1.trim().toLowerCase()
      ) {
        throw new Error(`SHA-1 mismatch for ${assetId}: expected ${expectedRawSha1}, got ${sha1Hex}`);
      }

      if (exifPatched) {
        const isValidJpeg: boolean = first0 === 0xff && first1 === 0xd8 && prevByte === 0xff && lastByte === 0xd9;
        const isValidPng: boolean = first0 === 0x89 && first1 === 0x50;
        if (!isValidJpeg && !isValidPng) {
          throw new Error(`Corrupted EXIF-patched image framing for ${assetId}`);
        }
      }

      return new DownloadedFileResult(targetFilePath, sha1Hex, bytesWritten, exifPatched);
    } catch (err) {
      if (outFile !== null) {
        try {
          fileIo.closeSync(outFile);
        } catch (_) {
          // ignore
        }
        outFile = null;
      }
      safeUnlink(targetFilePath);
      throw new Error(toErrorMessage(err as Object));
    } finally {
      if (outFile !== null) {
        try {
          fileIo.closeSync(outFile);
        } catch (_) {
          // ignore
        }
      }
      req.off('headersReceive');
      req.off('dataReceive');
      req.destroy();
    }
  }

  async ackPulled(req: AckPulledRequest): Promise<AckPulledResponse> {
    return await this.requestJson<AckPulledResponse>(
      `${this.base}/api/v1/sync/ack-pulled`,
      http.RequestMethod.POST,
      JSON.stringify(req),
      'ackPulled',
      60000
    );
  }

  async ackCleaned(deviceId: string, localIds: string[]): Promise<number> {
    const payload: ConfirmDeletesRequest = {
      device_id: deviceId,
      local_ids: localIds
    };
    const resp: AckCleanedResponse = await this.requestJson<AckCleanedResponse>(
      `${this.base}/api/v1/sync/ack-cleaned`,
      http.RequestMethod.POST,
      JSON.stringify(payload),
      'ackCleaned',
      60000
    );
    return resp.cleaned;
  }

  async getDeviceTimestamps(deviceId: string): Promise<DeviceTimestampsResponse> {
    return await this.requestJson<DeviceTimestampsResponse>(
      `${this.base}/api/v1/sync/device-timestamps?device_id=${encodeURIComponent(deviceId)}`,
      http.RequestMethod.GET,
      null,
      'getDeviceTimestamps',
      60000
    );
  }
}
