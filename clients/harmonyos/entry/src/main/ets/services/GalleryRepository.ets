import { abilityAccessCtrl, bundleManager, common, Permissions } from '@kit.AbilityKit';
import { dataSharePredicates } from '@kit.ArkData';
import { taskpool } from '@kit.ArkTS';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { fileIo, fileUri, statfs } from '@kit.CoreFileKit';
import { image } from '@kit.ImageKit';
import { photoAccessHelper } from '@kit.MediaLibraryKit';
import {
  InsertedAssetResult,
  LocalMediaItem,
  PullAssetItemDto
} from '../models/SyncModels';
import {
  extractBaseTitle,
  guessMimeType,
  normalizeEpochSeconds,
  sanitizeExtension
} from '../utils/Formatters';

const REQUIRED_PERMISSIONS: Permissions[] = [
  'ohos.permission.READ_IMAGEVIDEO',
  'ohos.permission.WRITE_IMAGEVIDEO'
];

const ALL_MEDIA_PERMISSIONS: Permissions[] = [
  'ohos.permission.READ_IMAGEVIDEO',
  'ohos.permission.WRITE_IMAGEVIDEO',
  'ohos.permission.MEDIA_LOCATION'
];

@Concurrent
function computeSha1Worker(uri: string): string {
  let file: fileIo.File | null = null;
  try {
    file = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY);
    const md: cryptoFramework.Md = cryptoFramework.createMd('SHA1');
    const chunkSize: number = 512 * 1024;
    const buf: ArrayBuffer = new ArrayBuffer(chunkSize);
    const fullView: Uint8Array = new Uint8Array(buf);
    while (true) {
      const readLen: number = fileIo.readSync(file.fd, buf);
      if (readLen <= 0) {
        break;
      }
      const slice: Uint8Array = readLen === chunkSize ? fullView : new Uint8Array(buf, 0, readLen);
      md.updateSync({ data: slice });
    }
    const digest: cryptoFramework.DataBlob = md.digestSync();
    const bytes: Uint8Array = digest.data;
    const hexChars: string = '0123456789abcdef';
    let out: string = '';
    for (let i: number = 0; i < bytes.length; i++) {
      const v: number = bytes[i];
      out += hexChars[(v >> 4) & 0x0f] + hexChars[v & 0x0f];
    }
    return `OK|${out}`;
  } catch (err) {
    const e: Error = err as Error;
    const msg: string = (e !== null && e !== undefined && e.message) ? e.message : String(err);
    return `ERR|${msg}`;
  } finally {
    if (file !== null) {
      try {
        fileIo.closeSync(file);
      } catch (_) {
        // ignore
      }
    }
  }
}

export class GalleryRepository {
  private context: common.UIAbilityContext;
  private userAlbumCache: Map<string, photoAccessHelper.Album> = new Map<string, photoAccessHelper.Album>();

  constructor(context: common.UIAbilityContext) {
    this.context = context;
  }

  private getHelper(): photoAccessHelper.PhotoAccessHelper {
    return photoAccessHelper.getPhotoAccessHelper(this.context);
  }

  async hasGalleryPermissions(): Promise<boolean> {
    try {
      const bundleInfo: bundleManager.BundleInfo = await bundleManager.getBundleInfoForSelf(
        bundleManager.BundleFlag.GET_BUNDLE_INFO_WITH_APPLICATION
      );
      const tokenId: number = bundleInfo.appInfo.accessTokenId;
      const atManager: abilityAccessCtrl.AtManager = abilityAccessCtrl.createAtManager();
      for (let i: number = 0; i < REQUIRED_PERMISSIONS.length; i++) {
        const status: abilityAccessCtrl.GrantStatus = atManager.checkAccessTokenSync(tokenId, REQUIRED_PERMISSIONS[i]);
        if (status !== abilityAccessCtrl.GrantStatus.PERMISSION_GRANTED) {
          return false;
        }
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  async requestGalleryPermissions(): Promise<boolean> {
    try {
      const atManager: abilityAccessCtrl.AtManager = abilityAccessCtrl.createAtManager();
      const result = await atManager.requestPermissionsFromUser(this.context, ALL_MEDIA_PERMISSIONS);
      if (result.authResults.length < 2) {
        return false;
      }
      // Require READ_IMAGEVIDEO and WRITE_IMAGEVIDEO; MEDIA_LOCATION is best-effort
      return result.authResults[0] === 0 && result.authResults[1] === 0;
    } catch (_) {
      return false;
    }
  }

  async availableStorageBytes(): Promise<number> {
    try {
      const freeBytes: number = await statfs.getFreeSize(this.context.filesDir);
      return freeBytes > 0 ? freeBytes : 0;
    } catch (_) {
      return 0;
    }
  }

  /**
   * Collects uri -> albumName mappings for a specific (AlbumType, AlbumSubtype) pair.
   */
  private async collectAlbumsByType(
    helper: photoAccessHelper.PhotoAccessHelper,
    albumType: photoAccessHelper.AlbumType,
    albumSubtype: photoAccessHelper.AlbumSubtype,
    uriToAlbum: Map<string, string>
  ): Promise<number> {
    let albumCount: number = 0;
    const albumPredicates: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
    let albumFetchResult: photoAccessHelper.FetchResult<photoAccessHelper.Album> | null = null;
    try {
      albumFetchResult = await helper.getAlbums(
        albumType,
        albumSubtype,
        { fetchColumns: [], predicates: albumPredicates }
      );
      const albums: photoAccessHelper.Album[] = await albumFetchResult.getAllObjects();
      for (let i: number = 0; i < albums.length; i++) {
        const album: photoAccessHelper.Album = albums[i];
        const albumName: string = (album.albumName || '').trim();
        if (albumName.length === 0) {
          continue;
        }
        albumCount++;
        let assetResult: photoAccessHelper.FetchResult<photoAccessHelper.PhotoAsset> | null = null;
        try {
          const itemPred: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
          assetResult = await album.getAssets({
            fetchColumns: [photoAccessHelper.PhotoKeys.URI],
            predicates: itemPred
          });
          const count: number = assetResult.getCount();
          if (count > 0) {
            const assets: photoAccessHelper.PhotoAsset[] = await assetResult.getAllObjects();
            for (let j: number = 0; j < assets.length; j++) {
              const uri: string = assets[j].uri;
              if (uri && !uriToAlbum.has(uri)) {
                uriToAlbum.set(uri, albumName);
              }
            }
          }
        } catch (_) {
          // skip unreadable album
        } finally {
          if (assetResult !== null) {
            assetResult.close();
          }
        }
      }
    } catch (_) {
      // ignore if album type is unavailable on this API level
    } finally {
      if (albumFetchResult !== null) {
        albumFetchResult.close();
      }
    }
    return albumCount;
  }

  /**
   * Builds a map of photo URI -> Album name covering:
   * 1. USER albums (user-created albums)
   * 2. SOURCE albums (API 23+ HarmonyOS 6.1/7 app source albums: Camera, Screenshots, WeChat, QQ, Douyin, etc.)
   * 3. SOURCE_GENERIC_FROM_FILE_MANAGER (API 26+)
   */
  private async buildAlbumMap(helper: photoAccessHelper.PhotoAccessHelper): Promise<Map<string, string>> {
    const uriToAlbum: Map<string, string> = new Map<string, string>();
    // 1. Custom user albums take highest priority
    await this.collectAlbumsByType(
      helper,
      photoAccessHelper.AlbumType.USER,
      photoAccessHelper.AlbumSubtype.USER_GENERIC,
      uriToAlbum
    );
    // 2. App/System source albums (AlbumType.SOURCE = 2048, AlbumSubtype.SOURCE_GENERIC = 2049 on API 23+)
    await this.collectAlbumsByType(
      helper,
      2048 as photoAccessHelper.AlbumType,
      2049 as photoAccessHelper.AlbumSubtype,
      uriToAlbum
    );
    // 3. File-manager source albums (AlbumSubtype.SOURCE_GENERIC_FROM_FILE_MANAGER = 2050 on API 26+)
    await this.collectAlbumsByType(
      helper,
      2048 as photoAccessHelper.AlbumType,
      2050 as photoAccessHelper.AlbumSubtype,
      uriToAlbum
    );
    return uriToAlbum;
  }

  private inferAlbumFromFilename(displayName: string, isVideo: boolean): string | null {
    const lower: string = displayName.toLowerCase();
    if (lower.startsWith('screenshot_') || lower.startsWith('screenshot-') || lower.includes('截屏')) {
      return '截屏';
    }
    if (lower.startsWith('svid_') || lower.startsWith('screenrecord')) {
      return '屏幕录制';
    }
    if (lower.startsWith('mmexport') || lower.startsWith('wx_camera_') || lower.startsWith('micromsg')) {
      return '微信';
    }
    if (lower.startsWith('qq_') || lower.includes('mqq')) {
      return 'QQ';
    }
    if (lower.startsWith('img_') || lower.startsWith('vid_') || lower.startsWith('pxl_')) {
      return isVideo ? '视频' : '相机';
    }
    return isVideo ? '视频' : null;
  }

  /**
   * Scans all local gallery images and videos with explicit PhotoKeys projection.
   */
  async scanAllMedia(): Promise<LocalMediaItem[]> {
    const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
    const uriToAlbum: Map<string, string> = await this.buildAlbumMap(helper);

    const predicates: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
    const fetchOptions: photoAccessHelper.FetchOptions = {
      fetchColumns: [
        photoAccessHelper.PhotoKeys.URI,
        photoAccessHelper.PhotoKeys.PHOTO_TYPE,
        photoAccessHelper.PhotoKeys.DISPLAY_NAME,
        photoAccessHelper.PhotoKeys.SIZE,
        photoAccessHelper.PhotoKeys.DATE_TAKEN,
        photoAccessHelper.PhotoKeys.DATE_MODIFIED,
        photoAccessHelper.PhotoKeys.DATE_ADDED,
        photoAccessHelper.PhotoKeys.TITLE
      ],
      predicates: predicates
    };

    const items: LocalMediaItem[] = [];
    let fetchResult: photoAccessHelper.FetchResult<photoAccessHelper.PhotoAsset> | null = null;
    try {
      fetchResult = await helper.getAssets(fetchOptions);
      const count: number = fetchResult.getCount();
      if (count <= 0) {
        return items;
      }

      const assets: photoAccessHelper.PhotoAsset[] = await fetchResult.getAllObjects();
      for (let i: number = 0; i < assets.length; i++) {
        const asset: photoAccessHelper.PhotoAsset = assets[i];
        const uri: string = asset.uri;
        if (!uri || uri.length === 0) {
          continue;
        }
        const isVideo: boolean = asset.photoType === photoAccessHelper.PhotoType.VIDEO;
        const displayName: string = asset.displayName && asset.displayName.length > 0
          ? asset.displayName
          : `${extractBaseTitle(uri)}.${isVideo ? 'mp4' : 'jpg'}`;
        const fileSize: number = Number(asset.get(photoAccessHelper.PhotoKeys.SIZE)) || 0;
        if (fileSize <= 0) {
          continue;
        }
        const rawTaken: number = Number(asset.get(photoAccessHelper.PhotoKeys.DATE_TAKEN)) || 0;
        const rawMod: number = Number(asset.get(photoAccessHelper.PhotoKeys.DATE_MODIFIED)) || 0;
        const rawAdded: number = Number(asset.get(photoAccessHelper.PhotoKeys.DATE_ADDED)) || 0;

        const modSec: number = normalizeEpochSeconds(rawMod > 0 ? rawMod : rawAdded);
        const takenSec: number = normalizeEpochSeconds(rawTaken > 0 ? rawTaken : (rawMod > 0 ? rawMod : rawAdded));
        const mappedAlbum: string | null = uriToAlbum.has(uri) ? (uriToAlbum.get(uri) || null) : null;
        const albumName: string | null = mappedAlbum !== null ? mappedAlbum : this.inferAlbumFromFilename(displayName, isVideo);

        items.push(
          new LocalMediaItem(
            uri,
            uri,
            displayName,
            guessMimeType(displayName, isVideo),
            isVideo ? 'VIDEO' : 'IMAGE',
            fileSize,
            takenSec,
            modSec,
            albumName,
            asset
          )
        );
      }
    } finally {
      if (fetchResult !== null) {
        fetchResult.close();
      }
    }

    return items;
  }

  /**
   * Computes streaming SHA-1 hex digest off the main thread in TaskPool using 512 KB chunks
   * and synchronous native OpenSSL digest updates (O(1) RAM, multi-core).
   */
  async computeSha1Hex(uri: string): Promise<string> {
    const raw: Object = await taskpool.execute(computeSha1Worker, uri);
    const str: string = String(raw);
    if (str.startsWith('OK|')) {
      return str.substring(3);
    }
    const reason: string = str.startsWith('ERR|') ? str.substring(4) : str;
    throw new Error(`SHA-1 failed: ${reason}`);
  }

  /**
   * Refreshes the cached map of HarmonyOS user albums before a pull batch run.
   */
  async refreshUserAlbumCache(): Promise<void> {
    this.userAlbumCache.clear();
    const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
    const predicates: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
    let fetchResult: photoAccessHelper.FetchResult<photoAccessHelper.Album> | null = null;
    try {
      fetchResult = await helper.getAlbums(
        photoAccessHelper.AlbumType.USER,
        photoAccessHelper.AlbumSubtype.USER_GENERIC,
        { fetchColumns: [], predicates: predicates }
      );
      const albums: photoAccessHelper.Album[] = await fetchResult.getAllObjects();
      for (let i: number = 0; i < albums.length; i++) {
        const album: photoAccessHelper.Album = albums[i];
        const name: string = (album.albumName || '').trim();
        if (name.length > 0) {
          this.userAlbumCache.set(name, album);
        }
      }
    } catch (_) {
      // ignore
    } finally {
      if (fetchResult !== null) {
        fetchResult.close();
      }
    }
  }

  /**
   * Inserts a downloaded & verified asset into the HarmonyOS Media Library via MediaAssetChangeRequest.
   * When [deferAlbumLink] is true, returns the created PhotoAsset handle and matching target album name
   * without issuing a per-item MediaAlbumChangeRequest IPC, so SyncRunner can batch addAssets() per album.
   */
  async insertPulledAsset(
    item: PullAssetItemDto,
    downloadedFilePath: string,
    defaultAlbumName: string,
    deferAlbumLink: boolean = false
  ): Promise<InsertedAssetResult> {
    const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
    const isVideo: boolean = item.media_type.toUpperCase() === 'VIDEO' ||
      item.mime_type.toLowerCase().startsWith('video/');
    const photoType: photoAccessHelper.PhotoType = isVideo
      ? photoAccessHelper.PhotoType.VIDEO
      : photoAccessHelper.PhotoType.IMAGE;
    const ext: string = sanitizeExtension(item.original_filename, item.mime_type, isVideo);
    const title: string = extractBaseTitle(item.original_filename);

    const createOptions: photoAccessHelper.CreateOptions = {
      title: title
    };
    const assetRequest: photoAccessHelper.MediaAssetChangeRequest =
      photoAccessHelper.MediaAssetChangeRequest.createAssetRequest(
        this.context,
        photoType,
        ext,
        createOptions
      );

    const resourceType: photoAccessHelper.ResourceType = isVideo
      ? photoAccessHelper.ResourceType.VIDEO_RESOURCE
      : photoAccessHelper.ResourceType.IMAGE_RESOURCE;
    const srcUri: string = fileUri.getUriFromPath(downloadedFilePath);
    assetRequest.addResource(resourceType, srcUri);
    await helper.applyChanges(assetRequest);

    const createdAsset: photoAccessHelper.PhotoAsset = assetRequest.getAsset();
    const createdUri: string = createdAsset.uri;

    let actualModSec: number = Math.floor(Date.now() / 1000);
    try {
      const rawMod: number = Number(createdAsset.get(photoAccessHelper.PhotoKeys.DATE_MODIFIED)) || 0;
      if (rawMod > 0) {
        actualModSec = normalizeEpochSeconds(rawMod);
      }
    } catch (_) {
      // DATE_MODIFIED may not be projected on newly created handle; fallback to now
    }

    const desiredAlbum: string = (item.album_name !== null && item.album_name !== undefined && item.album_name.trim().length > 0)
      ? item.album_name.trim()
      : defaultAlbumName.trim();
    const matchedAlbum: string | null = (desiredAlbum.length > 0 && this.userAlbumCache.has(desiredAlbum))
      ? desiredAlbum
      : null;

    if (deferAlbumLink) {
      return new InsertedAssetResult(createdUri, actualModSec, matchedAlbum, matchedAlbum !== null ? createdAsset : null);
    }

    let addedAlbum: string | null = null;
    if (matchedAlbum !== null) {
      const linked: number = await this.addAssetsToUserAlbumBatch(matchedAlbum, [createdAsset]);
      if (linked > 0) {
        addedAlbum = matchedAlbum;
      }
    }

    return new InsertedAssetResult(createdUri, actualModSec, addedAlbum, null);
  }

  /**
   * Adds multiple newly created PhotoAssets into a cached HarmonyOS User Album in a single Binder IPC.
   */
  async addAssetsToUserAlbumBatch(albumName: string, assets: photoAccessHelper.PhotoAsset[]): Promise<number> {
    if (assets.length === 0 || !this.userAlbumCache.has(albumName)) {
      return 0;
    }
    const targetAlbum: photoAccessHelper.Album | undefined = this.userAlbumCache.get(albumName);
    if (targetAlbum === undefined) {
      return 0;
    }
    try {
      const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
      const albumReq: photoAccessHelper.MediaAlbumChangeRequest =
        new photoAccessHelper.MediaAlbumChangeRequest(targetAlbum);
      albumReq.addAssets(assets);
      await helper.applyChanges(albumReq);
      return assets.length;
    } catch (_) {
      // Asset is already safely stored in system library; album linkage is best-effort
      return 0;
    }
  }

  async loadLocalThumbnail(asset: photoAccessHelper.PhotoAsset | null, sizePx: number = 320): Promise<image.PixelMap | null> {
    if (asset === null) {
      return null;
    }
    try {
      if (sizePx <= 400) {
        return await asset.getThumbnail();
      }
      const sz: image.Size = { width: sizePx, height: sizePx };
      return await asset.getThumbnail(sz);
    } catch (_) {
      return null;
    }
  }
}
