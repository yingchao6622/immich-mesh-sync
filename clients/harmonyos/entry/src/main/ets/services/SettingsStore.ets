import { common } from '@kit.AbilityKit';
import { preferences } from '@kit.ArkData';
import { BusinessError, deviceInfo } from '@kit.BasicServicesKit';
import { asset } from '@kit.AssetStoreKit';
import { util } from '@kit.ArkTS';
import { SyncSettings } from '../models/SyncModels';
import { clampInt } from '../utils/Formatters';

const PREF_NAME: string = 'immich_mesh_sync_prefs';
const TOKEN_ALIAS: string = 'immich_mesh_sync_token';
const TOKEN_SOURCE_KEY: string = 'sync_token_source';
const ASSET_NOT_FOUND_CODE: number = 24000002;

class SecureReadResult {
  status: string;
  token: string;

  constructor(status: string, token: string) {
    this.status = status;
    this.token = token;
  }
}

export class SettingsStore {
  private context: common.UIAbilityContext;
  private pref: preferences.Preferences | null = null;

  constructor(context: common.UIAbilityContext) {
    this.context = context;
  }

  private async getPref(): Promise<preferences.Preferences> {
    if (this.pref === null) {
      this.pref = await preferences.getPreferences(this.context, PREF_NAME);
    }
    return this.pref;
  }

  private defaultDeviceName(): string {
    const market: string = deviceInfo.marketName;
    if (market && market.trim().length > 0) {
      return market.trim();
    }
    const model: string = deviceInfo.productModel;
    if (model && model.trim().length > 0) {
      return model.trim();
    }
    return 'HarmonyOS Device';
  }

  private async readSecureToken(): Promise<SecureReadResult> {
    try {
      const encoder: util.TextEncoder = new util.TextEncoder();
      const alias: Uint8Array = encoder.encodeInto(TOKEN_ALIAS);
      const query: asset.AssetMap = new Map<asset.Tag, asset.Value>();
      query.set(asset.Tag.ALIAS, alias);
      query.set(asset.Tag.RETURN_TYPE, asset.ReturnType.ALL);
      const results: asset.AssetMap[] = await asset.query(query);
      if (results.length === 0) {
        return new SecureReadResult('not_found', '');
      }
      const secret: asset.Value | undefined = results[0].get(asset.Tag.SECRET);
      if (!(secret instanceof Uint8Array)) {
        return new SecureReadResult('error', '');
      }
      const decoder: util.TextDecoder = util.TextDecoder.create('utf-8', { ignoreBOM: true });
      return new SecureReadResult('found', decoder.decodeToString(secret));
    } catch (err) {
      const error: BusinessError = err as BusinessError;
      if (error.code === ASSET_NOT_FOUND_CODE) {
        return new SecureReadResult('not_found', '');
      }
      console.warn(`AssetStore token read failed, code=${error.code}`);
      return new SecureReadResult('error', '');
    }
  }

  private async writeSecureToken(token: string): Promise<boolean> {
    try {
      const encoder: util.TextEncoder = new util.TextEncoder();
      const alias: Uint8Array = encoder.encodeInto(TOKEN_ALIAS);
      const secret: Uint8Array = encoder.encodeInto(token);
      const attributes: asset.AssetMap = new Map<asset.Tag, asset.Value>();
      attributes.set(asset.Tag.ALIAS, alias);
      attributes.set(asset.Tag.SECRET, secret);
      attributes.set(asset.Tag.ACCESSIBILITY, asset.Accessibility.DEVICE_FIRST_UNLOCKED);
      attributes.set(asset.Tag.CONFLICT_RESOLUTION, asset.ConflictResolution.OVERWRITE);
      await asset.add(attributes);
      return true;
    } catch (err) {
      const error: BusinessError = err as BusinessError;
      console.warn(`AssetStore token write failed, code=${error.code}`);
      return false;
    }
  }

  private async removeSecureToken(): Promise<boolean> {
    try {
      const encoder: util.TextEncoder = new util.TextEncoder();
      const alias: Uint8Array = encoder.encodeInto(TOKEN_ALIAS);
      const query: asset.AssetMap = new Map<asset.Tag, asset.Value>();
      query.set(asset.Tag.ALIAS, alias);
      await asset.remove(query);
      return true;
    } catch (err) {
      const error: BusinessError = err as BusinessError;
      if (error.code === ASSET_NOT_FOUND_CODE) {
        return true;
      }
      console.warn(`AssetStore token removal failed, code=${error.code}`);
      return false;
    }
  }

  async load(): Promise<SyncSettings> {
    const p: preferences.Preferences = await this.getPref();
    const s: SyncSettings = new SyncSettings();

    let savedDeviceId: string = String(await p.get('device_id', ''));
    if (savedDeviceId.trim().length === 0) {
      const uuid: string = util.generateRandomUUID(true).replace(/-/g, '').substring(0, 8);
      savedDeviceId = `harmonyos-${uuid}`;
      await p.put('device_id', savedDeviceId);
      await p.flush();
    }

    s.serverUrl = String(await p.get('server_url', 'http://192.168.1.100:8090'));
    const tokenSource: string = String(await p.get(TOKEN_SOURCE_KEY, ''));
    const legacyToken: string = String(await p.get('sync_token', '')).trim();
    const secureRead: SecureReadResult = await this.readSecureToken();

    if (tokenSource === 'prefs') {
      s.syncToken = legacyToken;
    } else if (secureRead.status === 'found' && secureRead.token.length > 0) {
      s.syncToken = secureRead.token;
      let dirty: boolean = false;
      if (await p.has('sync_token')) {
        await p.delete('sync_token');
        dirty = true;
      }
      if (tokenSource !== 'asset') {
        await p.put(TOKEN_SOURCE_KEY, 'asset');
        dirty = true;
      }
      if (dirty) {
        await p.flush();
      }
    } else if (secureRead.status === 'not_found') {
      s.syncToken = legacyToken;
      if (legacyToken.length > 0 && await this.writeSecureToken(legacyToken)) {
        const verified: SecureReadResult = await this.readSecureToken();
        if (verified.status === 'found' && verified.token === legacyToken) {
          await p.put(TOKEN_SOURCE_KEY, 'asset');
          await p.delete('sync_token');
          await p.flush();
        }
      }
    } else {
      // Transient AssetStore read error: preserve any legacy fallback without overwriting AssetStore.
      s.syncToken = legacyToken;
    }
    s.deviceId = savedDeviceId;
    s.deviceName = String(await p.get('device_name', this.defaultDeviceName()));
    s.hashConcurrency = clampInt(Number(await p.get('hash_concurrency', 4)), 1, 8);
    s.smallUploadConcurrency = clampInt(Number(await p.get('small_upload_concurrency', 6)), 1, 12);
    s.largeUploadConcurrency = clampInt(Number(await p.get('large_upload_concurrency', 2)), 1, 4);
    s.downloadConcurrency = clampInt(Number(await p.get('download_concurrency', 8)), 1, 16);
    s.largeFileThresholdMb = clampInt(Number(await p.get('large_file_threshold_mb', 50)), 10, 500);
    s.pullBatchSize = clampInt(Number(await p.get('pull_batch_size', 100)), 20, 500);
    s.maxRetries = clampInt(Number(await p.get('max_retries', 3)), 0, 5);
    s.patchExifForNonExifImages = Boolean(await p.get('patch_exif', true));
    s.convertHdrHeicToSdrJpg = Boolean(await p.get('convert_hdr_heic_to_sdr_jpg', true));
    s.keepScreenOn = Boolean(await p.get('keep_screen_on', true));
    const defaultAlbum: string = String(await p.get('default_unassigned_album', 'Camera')).trim();
    s.defaultUnassignedAlbum = defaultAlbum.length > 0 ? defaultAlbum : 'Camera';
    s.syncAlbumsOnUpload = Boolean(await p.get('sync_albums_on_upload', true));

    return s;
  }

  async save(s: SyncSettings): Promise<void> {
    const p: preferences.Preferences = await this.getPref();
    await p.put('server_url', s.serverUrl.trim());
    const trimmedToken: string = s.syncToken.trim();
    if (trimmedToken.length === 0) {
      if (!(await this.removeSecureToken())) {
        throw new Error('无法从系统安全存储清除同步令牌');
      }
      await p.put(TOKEN_SOURCE_KEY, 'none');
      await p.delete('sync_token');
    } else if (await this.writeSecureToken(trimmedToken)) {
      await p.put(TOKEN_SOURCE_KEY, 'asset');
      await p.delete('sync_token');
    } else if (await this.removeSecureToken()) {
      await p.put(TOKEN_SOURCE_KEY, 'prefs');
      await p.put('sync_token', trimmedToken);
    } else {
      throw new Error('无法更新系统安全存储中的同步令牌');
    }
    await p.put('device_id', s.deviceId.trim());
    await p.put('device_name', s.deviceName.trim() || this.defaultDeviceName());
    await p.put('hash_concurrency', clampInt(s.hashConcurrency, 1, 8));
    await p.put('small_upload_concurrency', clampInt(s.smallUploadConcurrency, 1, 12));
    await p.put('large_upload_concurrency', clampInt(s.largeUploadConcurrency, 1, 4));
    await p.put('download_concurrency', clampInt(s.downloadConcurrency, 1, 16));
    await p.put('large_file_threshold_mb', clampInt(s.largeFileThresholdMb, 10, 500));
    await p.put('pull_batch_size', clampInt(s.pullBatchSize, 20, 500));
    await p.put('max_retries', clampInt(s.maxRetries, 0, 5));
    await p.put('patch_exif', s.patchExifForNonExifImages);
    await p.put('convert_hdr_heic_to_sdr_jpg', s.convertHdrHeicToSdrJpg);
    await p.put('keep_screen_on', s.keepScreenOn);
    await p.put('default_unassigned_album', s.defaultUnassignedAlbum.trim() || 'Camera');
    await p.put('sync_albums_on_upload', s.syncAlbumsOnUpload);
    await p.flush();
  }
}
