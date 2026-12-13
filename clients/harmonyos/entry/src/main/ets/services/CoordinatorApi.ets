import { http } from '@kit.NetworkKit';
import { rcp } from '@kit.RemoteCommunicationKit';
import { fileIo } from '@kit.CoreFileKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { taskpool, util } from '@kit.ArkTS';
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

@Concurrent
function prepareUploadWorker(uri: string, destination: string, size: number): boolean {
  const source: fileIo.File = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY);
  try {
    const output: fileIo.File = fileIo.openSync(destination,
      fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC);
    try {
      const buffer: ArrayBuffer = new ArrayBuffer(256 * 1024);
      let total: number = 0;
      while (true) {
        const read: number = fileIo.readSync(source.fd, buffer);
        if (read <= 0) break;
        if (fileIo.writeSync(output.fd, buffer, { length: read }) !== read) return false;
        total += read;
      }
      return total === size && total > 0;
    } finally {
      fileIo.closeSync(output);
    }
  } finally {
    fileIo.closeSync(source);
  }
}

interface AuthOnlyHeaders {
  'Authorization': string;
}

interface MultipartHeaders {
  'Authorization': string;
  'Content-Type': string;
  'Accept': string;
}

/**
 * Off-main-thread TaskPool worker that verifies a downloaded temp file in 512 KB chunks
 * using synchronous native OpenSSL SHA-1 (updateSync/digestSync) and checks Content-Length,
 * SHA-1 equality (when not EXIF-patched), or JPEG/PNG framing (when EXIF-patched).
 * Returns "OK|<sha1Hex>|<bytes>" or "ERR|<message>".
 */
@Concurrent
function verifyDownloadedFileWorker(
  filePath: string,
  expectedLen: number,
  exifPatched: boolean,
  expectedRawSha1: string
): string {
  let file: fileIo.File | null = null;
  try {
    file = fileIo.openSync(filePath, fileIo.OpenMode.READ_ONLY);
    const md: cryptoFramework.Md = cryptoFramework.createMd('SHA1');
    const chunkSize: number = 512 * 1024;
    const buf: ArrayBuffer = new ArrayBuffer(chunkSize);
    const fullView: Uint8Array = new Uint8Array(buf);

    let totalBytes: number = 0;
    let first0: number = -1;
    let first1: number = -1;
    let prevByte: number = -1;
    let lastByte: number = -1;

    while (true) {
      const readLen: number = fileIo.readSync(file.fd, buf);
      if (readLen <= 0) {
        break;
      }
      const view: Uint8Array = readLen === chunkSize ? fullView : new Uint8Array(buf, 0, readLen);
      if (totalBytes === 0 && readLen >= 1) {
        first0 = view[0];
      }
      if (totalBytes === 0 && readLen >= 2) {
        first1 = view[1];
      }
      if (totalBytes === 1 && first1 === -1) {
        first1 = view[0];
      }
      if (readLen >= 2) {
        prevByte = view[readLen - 2];
        lastByte = view[readLen - 1];
      } else {
        prevByte = lastByte;
        lastByte = view[0];
      }
      md.updateSync({ data: view });
      totalBytes += readLen;
    }

    if (totalBytes <= 0) {
      return 'ERR|Downloaded 0 bytes';
    }
    if (expectedLen > 0 && totalBytes !== expectedLen) {
      return `ERR|Truncated download: expected ${expectedLen} bytes, got ${totalBytes}`;
    }

    const digestBlob: cryptoFramework.DataBlob = md.digestSync();
    const digestBytes: Uint8Array = digestBlob.data;
    const hexChars: string = '0123456789abcdef';
    let sha1Hex: string = '';
    for (let i: number = 0; i < digestBytes.length; i++) {
      const v: number = digestBytes[i];
      sha1Hex += hexChars[(v >> 4) & 0x0f] + hexChars[v & 0x0f];
    }

    if (!exifPatched && expectedRawSha1.length > 0 && sha1Hex !== expectedRawSha1) {
      return `ERR|SHA-1 mismatch: expected ${expectedRawSha1}, got ${sha1Hex}`;
    }

    if (exifPatched) {
      const isValidJpeg: boolean = first0 === 0xff && first1 === 0xd8 && prevByte === 0xff && lastByte === 0xd9;
      const isValidPng: boolean = first0 === 0x89 && first1 === 0x50;
      if (!isValidJpeg && !isValidPng) {
        return 'ERR|Corrupted EXIF-patched image framing';
      }
    }

    return `OK|${sha1Hex}|${totalBytes}`;
  } catch (err) {
    const e: Error = err as Error;
    const msg: string = (e !== null && e !== undefined && e.message) ? e.message : String(err);
    return `ERR|${msg}`;
  } finally {
    if (file !== null) {
      try {
        fileIo.closeSync(file);
      } catch (_) {
        // ignore close failure
      }
    }
  }
}

function getHeaderIgnoreCase(headersObj: Object, targetLower: string): string {
  const entries: [string, Object][] = Object.entries(headersObj);
  for (let i: number = 0; i < entries.length; i++) {
    const key: string = entries[i][0].toLowerCase();
    if (key === targetLower) {
      const val: Object = entries[i][1];
      if (val === undefined || val === null) {
        return '';
      }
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
  private downloadSession: rcp.Session | null = null;

  constructor(baseUrl: string, token: string) {
    let trimmed: string = baseUrl.trim();
    while (trimmed.endsWith('/')) {
      trimmed = trimmed.substring(0, trimmed.length - 1);
    }
    this.base = trimmed;
    this.token = token.trim();
  }

  private getDownloadSession(): rcp.Session {
    if (this.downloadSession === null) {
      const headers: rcp.RequestHeaders = {
        'Authorization': `Bearer ${this.token}`
      };
      const connCfg: rcp.ConnectionConfiguration = {
        maxConnectionsPerHost: 16,
        maxTotalConnections: 32
      };
      const sessionCfg: rcp.SessionConfiguration = {
        headers: headers,
        connectionConfiguration: connCfg,
        requestConfiguration: {
          transfer: {
            autoRedirect: true,
            timeout: {
              connectMs: 20000,
              transferMs: 600000,
              inactivityMs: 60000
            }
          }
        }
      };
      this.downloadSession = rcp.createSession(sessionCfg);
    }
    return this.downloadSession;
  }

  /**
   * Releases the persistent RemoteCommunicationKit Keep-Alive connection pool.
   */
  close(): void {
    if (this.downloadSession !== null) {
      try {
        this.downloadSession.close();
      } catch (_) {
        // ignore close failure
      }
      this.downloadSession = null;
    }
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
        usingCache: false,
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

  async confirmDeletes(deviceId: string, localIds: string[], manifestId: string): Promise<ConfirmDeletesResponse> {
    const payload: ConfirmDeletesRequest = {
      manifest_id: manifestId,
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
    onBytesTransferred?: (delta: number) => void,
    liveVideoPath: string | null = null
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

    const req: http.HttpRequest = http.createHttp();
    try {
      const ready: boolean = await taskpool.execute(prepareUploadWorker, item.uri, tmpPath, item.fileSize) as boolean;
      if (!ready) throw new Error('上传临时文件长度不匹配');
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

      if (liveVideoPath !== null && liveVideoPath.length > 0) {
        try {
          if (fileIo.accessSync(liveVideoPath) && fileIo.statSync(liveVideoPath).size > 0) {
            const dot: number = item.displayName.lastIndexOf('.');
            const stem: string = dot > 0 ? item.displayName.substring(0, dot) : item.displayName;
            formParts.push({
              name: 'live_photo_video',
              contentType: 'video/mp4',
              filePath: liveVideoPath,
              remoteFileName: `${stem}.mp4`
            });
          } else {
            throw new Error("动态视频不存在");
          }
        } catch (_) {
          throw new Error("动态视频不可用，未上传静态图");
        }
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
        usingCache: false,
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
      const result: UploadResponse = JSON.parse(text) as UploadResponse;
      if (item.isMovingPhoto && !result.live_photo_video_id) throw new Error('动态视频未确认');
      return result;
    } finally {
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
        usingCache: false,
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
   * High-throughput download to [targetFilePath] using RemoteCommunicationKit (rcp) persistent
   * HTTP/1.1 Keep-Alive connection pooling + native C++ direct-to-file streaming (zero per-packet
   * ArkTS main-thread callbacks, zero fsync on throwaway temp files), followed by off-main-thread
   * TaskPool SHA-1 + Content-Length + JPEG/PNG framing verification.
   */
  async downloadToTempFile(
    assetId: string,
    patchExif: boolean,
    targetFilePath: string,
    expectedRawSha1: string | null = null,
    onBytesTransferred?: (delta: number) => void
  ): Promise<DownloadedFileResult> {
    const url: string = `${this.base}/api/v1/sync/download/${encodeURIComponent(assetId)}?patch_exif=${patchExif}`;
    const session: rcp.Session = this.getDownloadSession();

    try {
      safeUnlink(targetFilePath);
      const tNetStart: number = Date.now();
      const dlTarget: rcp.DownloadToFile = {
        kind: 'file',
        file: targetFilePath,
        keepLocal: false
      } as rcp.DownloadToFile;

      const resp: rcp.Response = await session.downloadToFile(url, dlTarget);
      const downloadMs: number = Date.now() - tNetStart;

      if (resp.statusCode < 200 || resp.statusCode >= 300) {
        throw new Error(`download ${assetId} failed (HTTP ${resp.statusCode})`);
      }

      const headersObj: Object = resp.headers as Object;
      const patchedVal: string = getHeaderIgnoreCase(headersObj, 'x-exif-patched');
      const exifPatched: boolean = patchedVal.toLowerCase() === 'true';
      let expectedLen: number = -1;
      const clVal: string = getHeaderIgnoreCase(headersObj, 'content-length');
      if (clVal.length > 0) {
        const parsed: number = Number(clVal);
        if (Number.isFinite(parsed) && parsed > 0) {
          expectedLen = parsed;
        }
      }

      const cleanExpectedSha1: string = expectedRawSha1 !== null ? expectedRawSha1.trim().toLowerCase() : '';
      const tVerifyStart: number = Date.now();
      const verifyRaw: Object = await taskpool.execute(
        verifyDownloadedFileWorker,
        targetFilePath,
        expectedLen,
        exifPatched,
        cleanExpectedSha1
      );
      const verifyMs: number = Date.now() - tVerifyStart;

      const verifyStr: string = String(verifyRaw);
      if (!verifyStr.startsWith('OK|')) {
        const reason: string = verifyStr.startsWith('ERR|') ? verifyStr.substring(4) : verifyStr;
        throw new Error(`${reason} (${assetId})`);
      }
      const parts: string[] = verifyStr.split('|');
      const sha1Hex: string = parts.length > 1 ? parts[1] : '';
      const bytesWritten: number = parts.length > 2 ? Number(parts[2]) : 0;

      if (onBytesTransferred !== undefined && bytesWritten > 0) {
        onBytesTransferred(bytesWritten);
      }

      return new DownloadedFileResult(
        targetFilePath,
        sha1Hex,
        bytesWritten,
        exifPatched,
        downloadMs,
        verifyMs
      );
    } catch (err) {
      safeUnlink(targetFilePath);
      throw new Error(toErrorMessage(err as Object));
    }
  }

  /**
   * Downloads a coordinator-remuxed faststart MP4 companion video for a Live/Motion Photo.
   * Returns true if a non-empty MP4 was written to [targetFilePath], false otherwise.
   */
  async downloadLiveVideoToFile(
    videoAssetId: string,
    targetFilePath: string,
    onBytesTransferred?: (delta: number) => void
  ): Promise<boolean> {
    const url: string = `${this.base}/api/v1/sync/live-video/${encodeURIComponent(videoAssetId)}`;
    const session: rcp.Session = this.getDownloadSession();
    try {
      safeUnlink(targetFilePath);
      const dlTarget: rcp.DownloadToFile = {
        kind: 'file',
        file: targetFilePath,
        keepLocal: false
      } as rcp.DownloadToFile;
      const resp: rcp.Response = await session.downloadToFile(url, dlTarget);
      if (resp.statusCode < 200 || resp.statusCode >= 300) {
        safeUnlink(targetFilePath);
        return false;
      }
      const st: fileIo.Stat = fileIo.statSync(targetFilePath);
      if (st.size <= 16) {
        safeUnlink(targetFilePath);
        return false;
      }
      if (onBytesTransferred !== undefined) {
        onBytesTransferred(st.size);
      }
      return true;
    } catch (_) {
      safeUnlink(targetFilePath);
      return false;
    }
  }

  /**
   * Opt-in full-resolution server HEIC -> Q95 JPG transcode for undecodable iOS HEICs.
   * Returns null when the coordinator does not support transcoding (501) or fails.
   */
  async downloadHeicCompatJpgBytes(assetId: string, patchExif: boolean): Promise<ArrayBuffer | null> {
    const req: http.HttpRequest = http.createHttp();
    try {
      const url: string =
        `${this.base}/api/v1/sync/download/${encodeURIComponent(assetId)}?heic_compat=jpg&patch_exif=${patchExif ? 'true' : 'false'}`;
      const resp: http.HttpResponse = await req.request(url, {
        method: http.RequestMethod.GET,
        header: this.authHeaders(),
        expectDataType: http.HttpDataType.ARRAY_BUFFER,
        usingCache: false,
        connectTimeout: 15000,
        readTimeout: 120000,
        maxLimit: 80 * 1024 * 1024
      });
      if (resp.responseCode < 200 || resp.responseCode >= 300) {
        return null;
      }
      if (resp.result instanceof ArrayBuffer) {
        const view: Uint8Array = new Uint8Array(resp.result);
        if (view.length >= 4 && view[0] === 0xff && view[1] === 0xd8) {
          return resp.result;
        }
      }
      return null;
    } catch (_) {
      return null;
    } finally {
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
