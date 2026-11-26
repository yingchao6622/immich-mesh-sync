import { common } from '@kit.AbilityKit';
import { preferences } from '@kit.ArkData';
import { deviceInfo } from '@kit.BasicServicesKit';
import { util } from '@kit.ArkTS';
import { SyncSettings } from '../models/SyncModels';
import { clampInt } from '../utils/Formatters';

const PREF_NAME: string = 'immich_mesh_sync_prefs';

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
    s.syncToken = String(await p.get('sync_token', ''));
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
    await p.put('sync_token', s.syncToken.trim());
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
