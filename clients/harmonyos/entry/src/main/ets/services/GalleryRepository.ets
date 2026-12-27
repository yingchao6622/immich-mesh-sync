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

export class RawAndPayloadSha1 {
  rawSha1: string = '';
  payloadSha1: string | null = null;

  constructor(rawSha1: string, payloadSha1: string | null) {
    this.rawSha1 = rawSha1;
    this.payloadSha1 = payloadSha1;
  }
}

@Concurrent
function computeRawAndPayloadSha1Worker(uri: string, includePayload: boolean): string {
  let file: fileIo.File | null = null;
  try {
    file = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY);
    const stat: fileIo.Stat = fileIo.statSync(file.fd);
    const fileSize: number = stat.size;
    const mdRaw: cryptoFramework.Md = cryptoFramework.createMd('SHA1');
    const hexChars: string = '0123456789abcdef';

    // Fixed 256 KiB streaming buffer (no full-file ArrayBuffer allocation!)
    const BUF_SIZE: number = 256 * 1024;
    const chunkBuf: ArrayBuffer = new ArrayBuffer(BUF_SIZE);
    const chunkView: Uint8Array = new Uint8Array(chunkBuf);
    let bufPos: number = 0;
    let bufLen: number = 0;
    let eof: boolean = false;
    const fd: number = file.fd;

    const refill = (): boolean => {
      if (eof) {
        return false;
      }
      const n: number = fileIo.readSync(fd, chunkBuf);
      if (n <= 0) {
        eof = true;
        bufPos = 0;
        bufLen = 0;
        return false;
      }
      const slice: Uint8Array = n === BUF_SIZE ? chunkView : new Uint8Array(chunkBuf, 0, n);
      mdRaw.updateSync({ data: slice });
      bufPos = 0;
      bufLen = n;
      return true;
    };

    const readByte = (): number => {
      if (bufPos >= bufLen && !refill()) {
        return -1;
      }
      return chunkView[bufPos++];
    };

    const readU16 = (): number => {
      const hi: number = readByte();
      if (hi < 0) {
        return -1;
      }
      const lo: number = readByte();
      if (lo < 0) {
        return -1;
      }
      return (hi << 8) | lo;
    };

    const readI32 = (): number => {
      const b0: number = readByte();
      if (b0 < 0) {
        return -1;
      }
      const b1: number = readByte();
      if (b1 < 0) {
        return -1;
      }
      const b2: number = readByte();
      if (b2 < 0) {
        return -1;
      }
      const b3: number = readByte();
      if (b3 < 0) {
        return -1;
      }
      return (((b0 << 24) >>> 0) + (b1 << 16) + (b2 << 8) + b3) >>> 0;
    };

    const consume = (mdPay: cryptoFramework.Md, length: number, include: boolean): boolean => {
      let remaining: number = length;
      while (remaining > 0) {
        if (bufPos >= bufLen && !refill()) {
          return false;
        }
        const take: number = Math.min(remaining, bufLen - bufPos);
        if (include) {
          mdPay.updateSync({ data: chunkView.subarray(bufPos, bufPos + take) });
        }
        bufPos += take;
        remaining -= take;
      }
      return true;
    };

    let payloadHex: string = '';
    const wantPayload: boolean = includePayload && fileSize >= 4 && fileSize <= 40 * 1024 * 1024;
    if (wantPayload) {
      const h0: number = readU16();
      let valid: boolean = false;
      const mdPay: cryptoFramework.Md = cryptoFramework.createMd('SHA1');

      if (h0 === 0xffd8) {
        // Streaming JPEG payload hash (byte-identical to Rust compute_image_payload_sha1 / Android ImageHashes.kt)
        mdPay.updateSync({ data: new Uint8Array([0x4a, 0x50, 0x45, 0x47, 0x3a]) }); // "JPEG:"
        let hashedAny: boolean = false;
        while (true) {
          if (readByte() !== 0xff) {
            valid = false;
            break;
          }
          let marker: number = readByte();
          while (marker === 0xff) {
            marker = readByte();
          }
          if (marker < 0) {
            valid = false;
            break;
          }
          if ((marker >= 0xd0 && marker <= 0xd7) || marker <= 1) {
            continue;
          }
          const include: boolean = !(marker >= 0xe0 && marker <= 0xef) && marker !== 0xfe;
          if (include) {
            mdPay.updateSync({ data: new Uint8Array([0xff, marker]) });
            hashedAny = true;
          }
          if (marker === 0xd9) {
            valid = hashedAny && readByte() === -1;
            break;
          }
          if (marker === 0xda) {
            // Trailing data after EOI may be a Motion Photo video trailer; refuse a still-only match.
            let lastTwo: number = 0;
            while (true) {
              if (bufPos >= bufLen && !refill()) {
                valid = lastTwo === 0xffd9;
                break;
              }
              const take: number = bufLen - bufPos;
              mdPay.updateSync({ data: chunkView.subarray(bufPos, bufPos + take) });
              for (let i: number = Math.max(bufPos, bufLen - 2); i < bufLen; i++) {
                lastTwo = ((lastTwo & 0xff) << 8) | chunkView[i];
              }
              bufPos = bufLen;
            }
            break;
          }
          const segLen: number = readU16();
          if (segLen < 2) {
            valid = false;
            break;
          }
          if (include) {
            mdPay.updateSync({ data: new Uint8Array([(segLen >> 8) & 0xff, segLen & 0xff]) });
          }
          if (!consume(mdPay, segLen - 2, include)) {
            valid = false;
            break;
          }
        }
      } else if (h0 === 0x8950) {
        const sigMid: number = readI32();
        const sigEnd: number = readU16();
        if (sigMid === 0x4e470d0a && sigEnd === 0x1a0a) {
          mdPay.updateSync({ data: new Uint8Array([0x50, 0x4e, 0x47, 0x3a]) }); // "PNG:"
          let hashedIhdr: boolean = false;
          while (true) {
            const len: number = readI32();
            if (len < 0 || len > 0x7fffffff) {
              valid = false;
              break;
            }
            const t0: number = readByte();
            const t1: number = readByte();
            const t2: number = readByte();
            const t3: number = readByte();
            if (t0 < 0 || t1 < 0 || t2 < 0 || t3 < 0) {
              valid = false;
              break;
            }
            const isSkip: boolean =
              (t0 === 0x65 && t1 === 0x58 && t2 === 0x49 && t3 === 0x66) || // eXIf
              (t0 === 0x74 && t1 === 0x45 && t2 === 0x58 && t3 === 0x74) || // tEXt
              (t0 === 0x69 && t1 === 0x54 && t2 === 0x58 && t3 === 0x74) || // iTXt
              (t0 === 0x7a && t1 === 0x54 && t2 === 0x58 && t3 === 0x74) || // zTXt
              (t0 === 0x74 && t1 === 0x49 && t2 === 0x4d && t3 === 0x45) || // tIME
              (t0 === 0x70 && t1 === 0x48 && t2 === 0x59 && t3 === 0x73);   // pHYs
            if (!isSkip) {
              if (t0 === 0x49 && t1 === 0x48 && t2 === 0x44 && t3 === 0x52) { // IHDR
                hashedIhdr = true;
              }
              mdPay.updateSync({ data: new Uint8Array([t0, t1, t2, t3]) });
            }
            if (!consume(mdPay, len, !isSkip)) {
              valid = false;
              break;
            }
            // Skip 4-byte CRC
            if (!consume(mdPay, 4, false)) {
              valid = false;
              break;
            }
            if (t0 === 0x49 && t1 === 0x45 && t2 === 0x4e && t3 === 0x44) { // IEND
              valid = hashedIhdr && readByte() === -1;
              break;
            }
          }
        }
      }

      if (valid) {
        const pd: Uint8Array = mdPay.digestSync().data;
        let pOut: string = '';
        for (let i: number = 0; i < pd.length; i++) {
          pOut += hexChars[(pd[i] >> 4) & 0x0f] + hexChars[pd[i] & 0x0f];
        }
        payloadHex = pOut;
      }
    }

    // Drain any remaining bytes so raw SHA-1 always covers the entire file.
    while (!eof) {
      if (!refill()) {
        break;
      }
      bufPos = bufLen;
    }

    const digest: cryptoFramework.DataBlob = mdRaw.digestSync();
    const rawBytes: Uint8Array = digest.data;
    let rawOut: string = '';
    for (let i: number = 0; i < rawBytes.length; i++) {
      const v: number = rawBytes[i];
      rawOut += hexChars[(v >> 4) & 0x0f] + hexChars[v & 0x0f];
    }
    return `OK|${rawOut}|${payloadHex}`;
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

export class HdrHeicConvertResult {
  filePath: string = '';
  sha1Hex: string = '';
  fileSize: number = 0;
  usedServerFallback: boolean = false;

  constructor(filePath: string, sha1Hex: string, fileSize: number, usedServerFallback: boolean) {
    this.filePath = filePath;
    this.sha1Hex = sha1Hex;
    this.fileSize = fileSize;
    this.usedServerFallback = usedServerFallback;
  }
}

function padExif2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

function writeU16LE(buf: Uint8Array, off: number, val: number): void {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >> 8) & 0xff;
}

function writeU32LE(buf: Uint8Array, off: number, val: number): void {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >> 8) & 0xff;
  buf[off + 2] = (val >> 16) & 0xff;
  buf[off + 3] = (val >>> 24) & 0xff;
}

function writeAsciiBytes(buf: Uint8Array, off: number, text: string): number {
  for (let i: number = 0; i < text.length; i++) {
    buf[off + i] = text.charCodeAt(i) & 0x7f;
  }
  buf[off + text.length] = 0;
  return off + text.length + 1;
}

function formatTzOffsetString(offsetSeconds: number): string {
  const sign: string = offsetSeconds >= 0 ? '+' : '-';
  const absSec: number = Math.abs(Math.round(offsetSeconds));
  const hours: number = Math.floor(absSec / 3600);
  const mins: number = Math.floor((absSec % 3600) / 60);
  return `${sign}${padExif2(hours)}:${padExif2(mins)}`;
}

function localDeviceTzOffsetSeconds(epochSeconds: number): number {
  const refMs: number = (Number.isFinite(epochSeconds) && epochSeconds > 631152000)
    ? epochSeconds * 1000
    : Date.now();
  return -(new Date(refMs).getTimezoneOffset()) * 60;
}

function normalizeExifDateString(raw: string | null | undefined): string | null {
  if (raw === null || raw === undefined) {
    return null;
  }
  const trimmed: string = raw.trim();
  if (trimmed.length < 19) {
    return null;
  }
  const candidate: string = trimmed.substring(0, 19).replace(/^(\d{4})-(\d{2})-(\d{2})[T ]/, '$1:$2:$3 ');
  if (/^\d{4}:\d{2}:\d{2} \d{2}:\d{2}:\d{2}$/.test(candidate)) {
    return candidate;
  }
  return null;
}

function normalizeExifOffsetString(raw: string | null | undefined): string | null {
  if (raw === null || raw === undefined) {
    return null;
  }
  const trimmed: string = raw.trim();
  if (/^[+-]\d{2}:\d{2}$/.test(trimmed)) {
    return trimmed;
  }
  return null;
}

/**
 * Formats wall-clock EXIF date string using server's (canonicalTakenAtSec + tzOffsetSeconds).
 * When Immich has no EXIF timezone, it stores local wall-clock time as UTC (tzOffsetSeconds == 0),
 * so adding tzOffsetSeconds and reading UTC components recovers the exact wall-clock date without +8h double shift.
 */
function formatExifWallClockFromEpoch(epochSeconds: number, tzOffsetSeconds: number): string {
  const safeOffset: number = Number.isFinite(tzOffsetSeconds) ? tzOffsetSeconds : 0;
  const shifted: Date = new Date((epochSeconds + safeOffset) * 1000);
  return `${shifted.getUTCFullYear()}:${padExif2(shifted.getUTCMonth() + 1)}:${padExif2(shifted.getUTCDate())} ` +
    `${padExif2(shifted.getUTCHours())}:${padExif2(shifted.getUTCMinutes())}:${padExif2(shifted.getUTCSeconds())}`;
}

/**
 * Builds a standard JPEG APP1 Exif 2.31 segment containing DateTimeOriginal, DateTimeDigitized,
 * and OffsetTimeOriginal so HarmonyOS Photos preserves the exact capture time and timeline order.
 */
function buildMinimalExifApp1(dtStr: string, tzStr: string): Uint8Array {
  // Little-Endian TIFF (115 bytes):
  // [0..8] TIFF header, [8..26] IFD0 (ExifIFDPointer->26), [26..68] ExifIFD (3 tags), [68..115] ASCII strings
  const tiffLen: number = 68 + 20 + 20 + 7;
  const app1TotalLen: number = 2 + 6 + tiffLen; // length field (2) + "Exif\0\0" (6) + tiff
  const out: Uint8Array = new Uint8Array(2 + app1TotalLen);

  // APP1 marker + big-endian length + "Exif\0\0"
  out[0] = 0xff;
  out[1] = 0xe1;
  out[2] = (app1TotalLen >> 8) & 0xff;
  out[3] = app1TotalLen & 0xff;
  out[4] = 0x45; // 'E'
  out[5] = 0x78; // 'x'
  out[6] = 0x69; // 'i'
  out[7] = 0x66; // 'f'
  out[8] = 0x00;
  out[9] = 0x00;

  const base: number = 10;
  // TIFF header ("II", 42, IFD0 offset 8)
  out[base] = 0x49;
  out[base + 1] = 0x49;
  writeU16LE(out, base + 2, 42);
  writeU32LE(out, base + 4, 8);

  // IFD0 @ 8
  writeU16LE(out, base + 8, 1);
  writeU16LE(out, base + 10, 0x8769);
  writeU16LE(out, base + 12, 4);
  writeU32LE(out, base + 14, 1);
  writeU32LE(out, base + 18, 26);
  writeU32LE(out, base + 22, 0);

  // ExifIFD @ 26 (3 entries)
  writeU16LE(out, base + 26, 3);
  // 0x9003 DateTimeOriginal (20 bytes @ 68)
  writeU16LE(out, base + 28, 0x9003);
  writeU16LE(out, base + 30, 2);
  writeU32LE(out, base + 32, 20);
  writeU32LE(out, base + 36, 68);
  // 0x9004 DateTimeDigitized (20 bytes @ 88)
  writeU16LE(out, base + 40, 0x9004);
  writeU16LE(out, base + 42, 2);
  writeU32LE(out, base + 44, 20);
  writeU32LE(out, base + 48, 88);
  // 0x9011 OffsetTimeOriginal (7 bytes @ 108)
  writeU16LE(out, base + 52, 0x9011);
  writeU16LE(out, base + 54, 2);
  writeU32LE(out, base + 56, 7);
  writeU32LE(out, base + 60, 108);
  // Next IFD = 0
  writeU32LE(out, base + 64, 0);

  let pos: number = base + 68;
  pos = writeAsciiBytes(out, pos, dtStr);
  pos = writeAsciiBytes(out, pos, dtStr);
  writeAsciiBytes(out, pos, tzStr);
  return out;
}

/**
 * Losslessly inserts an APP1 EXIF DateTimeOriginal segment right after JPEG SOI (FF D8)
 * if the JPEG does not already contain an Exif APP1 marker. Returns true when modified.
 */
function injectExifDateIntoJpegFile(jpgPath: string, dtStr: string, tzStr: string): boolean {
  if (dtStr.length !== 19 || tzStr.length !== 6) {
    return false;
  }
  let rf: fileIo.File | null = null;
  let wf: fileIo.File | null = null;
  try {
    const stat: fileIo.Stat = fileIo.statSync(jpgPath);
    if (stat.size < 4 || stat.size > 80 * 1024 * 1024) {
      return false;
    }
    const rawBuf: ArrayBuffer = new ArrayBuffer(stat.size);
    rf = fileIo.openSync(jpgPath, fileIo.OpenMode.READ_ONLY);
    const readLen: number = fileIo.readSync(rf.fd, rawBuf);
    fileIo.closeSync(rf);
    rf = null;
    if (readLen < 4) {
      return false;
    }
    const bytes: Uint8Array = new Uint8Array(rawBuf, 0, readLen);
    if (bytes[0] !== 0xff || bytes[1] !== 0xd8) {
      return false;
    }

    // Check if an Exif APP1 segment already exists
    let p: number = 2;
    while (p + 4 <= bytes.length) {
      if (bytes[p] !== 0xff) {
        break;
      }
      const marker: number = bytes[p + 1];
      if (marker === 0xda || marker === 0xd9) {
        break;
      }
      const segLen: number = ((bytes[p + 2] & 0xff) << 8) | (bytes[p + 3] & 0xff);
      if (segLen < 2 || p + 2 + segLen > bytes.length) {
        break;
      }
      if (
        marker === 0xe1 &&
        segLen >= 8 &&
        bytes[p + 4] === 0x45 &&
        bytes[p + 5] === 0x78 &&
        bytes[p + 6] === 0x69 &&
        bytes[p + 7] === 0x66 &&
        bytes[p + 8] === 0x00 &&
        bytes[p + 9] === 0x00
      ) {
        return false; // Already has EXIF APP1
      }
      p += 2 + segLen;
    }

    const app1: Uint8Array = buildMinimalExifApp1(dtStr, tzStr);
    const patched: Uint8Array = new Uint8Array(bytes.length + app1.length);
    patched[0] = 0xff;
    patched[1] = 0xd8;
    patched.set(app1, 2);
    patched.set(bytes.subarray(2), 2 + app1.length);

    wf = fileIo.openSync(jpgPath, fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC);
    fileIo.writeSync(wf.fd, patched.buffer, { length: patched.byteLength });
    fileIo.closeSync(wf);
    wf = null;
    return true;
  } catch (_) {
    // Best-effort EXIF date injection; original converted JPEG remains valid
    return false;
  } finally {
    if (rf !== null) {
      try {
        fileIo.closeSync(rf);
      } catch (_) {
        // ignore
      }
    }
    if (wf !== null) {
      try {
        fileIo.closeSync(wf);
      } catch (_) {
        // ignore
      }
    }
  }
}

/**
 * Inspects actual file header magic bytes to detect disguised formats
 * (e.g. QQ/WeChat JPEG photos saved with a .png filename extension).
 */
function sniffRealImageExtension(filePath: string): string | null {
  let rf: fileIo.File | null = null;
  try {
    rf = fileIo.openSync(filePath, fileIo.OpenMode.READ_ONLY);
    const hdrBuf: ArrayBuffer = new ArrayBuffer(12);
    const n: number = fileIo.readSync(rf.fd, hdrBuf);
    if (n < 4) {
      return null;
    }
    const b: Uint8Array = new Uint8Array(hdrBuf, 0, n);
    if (b[0] === 0xff && b[1] === 0xd8) {
      return 'jpg';
    }
    if (n >= 8 && b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47) {
      return 'png';
    }
    if (
      n >= 12 &&
      b[0] === 0x52 && b[1] === 0x49 && b[2] === 0x46 && b[3] === 0x46 &&
      b[8] === 0x57 && b[9] === 0x45 && b[10] === 0x42 && b[11] === 0x50
    ) {
      return 'webp';
    }
    if (n >= 12 && b[4] === 0x66 && b[5] === 0x74 && b[6] === 0x79 && b[7] === 0x70) {
      const brand: string = String.fromCharCode(b[8], b[9], b[10], b[11]).toLowerCase();
      if (brand === 'heic' || brand === 'heix' || brand === 'mif1' || brand === 'msf1' || brand === 'hevc') {
        return 'heic';
      }
    }
    return null;
  } catch (_) {
    return null;
  } finally {
    if (rf !== null) {
      try {
        fileIo.closeSync(rf);
      } catch (_) {
        // ignore
      }
    }
  }
}

export class PreparedImageResult {
  filePath: string = '';
  realExt: string = '';
  sha1Hex: string | null = null;
  fileSize: number = 0;
  exifPatched: boolean = false;

  constructor(
    filePath: string,
    realExt: string,
    sha1Hex: string | null,
    fileSize: number,
    exifPatched: boolean
  ) {
    this.filePath = filePath;
    this.realExt = realExt;
    this.sha1Hex = sha1Hex;
    this.fileSize = fileSize;
    this.exifPatched = exifPatched;
  }
}

class MovingPhotoDataHandler implements photoAccessHelper.MediaAssetDataHandler<photoAccessHelper.MovingPhoto> {
  private resolver: (mp: photoAccessHelper.MovingPhoto | null) => void;

  constructor(resolver: (mp: photoAccessHelper.MovingPhoto | null) => void) {
    this.resolver = resolver;
  }

  onDataPrepared(movingPhoto: photoAccessHelper.MovingPhoto): void {
    this.resolver(movingPhoto !== undefined && movingPhoto !== null ? movingPhoto : null);
  }
}

export class GalleryRepository {
  private context: common.UIAbilityContext;
  private userAlbumCache: Map<string, photoAccessHelper.Album> = new Map<string, photoAccessHelper.Album>();
  private userAlbumLowerCache: Map<string, string> = new Map<string, string>();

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
  scanComplete: boolean = false;

  async scanAllMedia(): Promise<LocalMediaItem[]> {
    this.scanComplete = false;
    const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
    const uriToAlbum: Map<string, string> = await this.buildAlbumMap(helper);

    const predicates: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
    const fetchOptions: photoAccessHelper.FetchOptions = {
      fetchColumns: [
        photoAccessHelper.PhotoKeys.URI,
        photoAccessHelper.PhotoKeys.PHOTO_TYPE,
        photoAccessHelper.PhotoKeys.PHOTO_SUBTYPE,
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
      this.scanComplete = assets.length === count;
      for (let i: number = 0; i < assets.length; i++) {
        const asset: photoAccessHelper.PhotoAsset = assets[i];
        const uri: string = asset.uri;
        if (!uri || uri.length === 0) {
          this.scanComplete = false;
          continue;
        }
        const isVideo: boolean = asset.photoType === photoAccessHelper.PhotoType.VIDEO;
        let isMovingPhoto: boolean = false;
        if (!isVideo) {
          try {
            const sub: number = Number(asset.get(photoAccessHelper.PhotoKeys.PHOTO_SUBTYPE)) || 0;
            isMovingPhoto = sub === photoAccessHelper.PhotoSubtype.MOVING_PHOTO;
          } catch (_) {
            this.scanComplete = false;
            continue;
          }
        }
        const displayName: string = asset.displayName && asset.displayName.length > 0
          ? asset.displayName
          : `${extractBaseTitle(uri)}.${isVideo ? 'mp4' : 'jpg'}`;
        const fileSize: number = Number(asset.get(photoAccessHelper.PhotoKeys.SIZE)) || 0;
        if (fileSize <= 0) {
          this.scanComplete = false;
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
            asset,
            isMovingPhoto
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

  async computeRawAndPayloadSha1(uri: string, includePayload: boolean): Promise<RawAndPayloadSha1> {
    const raw: Object = await taskpool.execute(computeRawAndPayloadSha1Worker, uri, includePayload);
    const str: string = String(raw);
    if (str.startsWith('OK|')) {
      const rest: string = str.substring(3);
      const sep: number = rest.indexOf('|');
      if (sep >= 0) {
        const rawHex: string = rest.substring(0, sep);
        const payHex: string = rest.substring(sep + 1);
        return new RawAndPayloadSha1(rawHex, payHex.length > 0 ? payHex : null);
      }
      return new RawAndPayloadSha1(rest, null);
    }
    const reason: string = str.startsWith('ERR|') ? str.substring(4) : str;
    throw new Error(`SHA-1 failed: ${reason}`);
  }

  /**
   * Refreshes the cached map of HarmonyOS user albums before a pull batch run.
   */
  async refreshUserAlbumCache(): Promise<void> {
    this.userAlbumCache.clear();
    this.userAlbumLowerCache.clear();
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
          const lower: string = name.toLowerCase();
          if (!this.userAlbumLowerCache.has(lower)) {
            this.userAlbumLowerCache.set(lower, name);
          }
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
   * Resolves a cloud album name to an existing HarmonyOS User Album name (exact or case-insensitive).
   */
  resolveMatchedUserAlbum(desiredAlbum: string): string | null {
    const clean: string = desiredAlbum.trim();
    if (clean.length === 0) {
      return null;
    }
    if (this.userAlbumCache.has(clean)) {
      return clean;
    }
    const matched: string | undefined = this.userAlbumLowerCache.get(clean.toLowerCase());
    return matched !== undefined ? matched : null;
  }

  hasMatchingUserAlbum(albumName: string): boolean {
    return this.resolveMatchedUserAlbum(albumName) !== null;
  }

  /**
   * Probes every downloaded HEIC/HEIF file against HarmonyOS's native ImageKit decoder so both
   * HDR and non-HDR undecodable iOS HEICs (e.g. iOS 26 HEIF screenshots with 10-bit PQ / 4:4:4 /
   * unsupported profiles that render black in Huawei Photos and break QQ sharing) are rescued,
   * while normal Huawei-compatible SDR & dual-layer HDR camera HEICs stay 100% untouched originals!
   *
   * Decision flow:
   * 1. Probe 64x64 local SDR RGBA_8888 decode:
   *    - Throws or all-black (maxRGB <= 8) => Huawei HEIF decoder cannot decode this file at all
   *      => Tier 2: fetch Immich server-rendered SDR preview, pack to JPG + inject EXIF date.
   * 2. Probe 64x64 local AUTO (HDR) decode:
   *    - Throws, OR (info.isHdr && UserComment mentions Screenshot)
   *      => Tier 1: local full-resolution SDR PixelMap -> JPG + inject EXIF date.
   * 3. Both probes succeed (normal camera SDR HEIC & normal camera HDR HEIC) => return null (keep original HEIC!).
   */
  async convertHdrHeicIfNeeded(
    heicFilePath: string,
    targetJpgPath: string,
    canonicalTakenAtSec: number,
    tzOffsetSeconds: number,
    fetchFallbackPreview: () => Promise<ArrayBuffer | null>,
    fetchServerCompatJpg?: () => Promise<ArrayBuffer | null>,
    explicitTzOffsetSeconds: number | null = null
  ): Promise<HdrHeicConvertResult | null> {
    let src: image.ImageSource | null = null;
    let probePm: image.PixelMap | null = null;
    let autoPm: image.PixelMap | null = null;
    let fullPm: image.PixelMap | null = null;
    let previewSrc: image.ImageSource | null = null;
    let packer: image.ImagePacker | null = null;
    let outFile: fileIo.File | null = null;

    try {
      let info: image.ImageInfo | null = null;
      let isHdr: boolean = false;
      try {
        src = image.createImageSource(heicFilePath);
        info = src.getImageInfoSync();
        isHdr = Boolean(info.isHdr);
      } catch (_) {
        info = null;
      }

      // Probe 1: Can HarmonyOS's native HEIF decoder produce real non-black SDR pixels?
      let localSdrUsable: boolean = false;
      if (src !== null && info !== null) {
        try {
          probePm = await src.createPixelMap({
            desiredDynamicRange: image.DecodingDynamicRange.SDR,
            desiredPixelFormat: image.PixelMapFormat.RGBA_8888,
            desiredSize: { width: 64, height: 64 }
          });
          const byteCount: number = probePm.getPixelBytesNumber();
          if (byteCount > 0) {
            const probeBuf: ArrayBuffer = new ArrayBuffer(byteCount);
            probePm.readPixelsToBufferSync(probeBuf);
            const pixels: Uint8Array = new Uint8Array(probeBuf);
            const stride: number = Math.max(4, Math.floor(pixels.length / 256) * 4);
            for (let i: number = 0; i + 2 < pixels.length; i += stride) {
              if (pixels[i] > 8 || pixels[i + 1] > 8 || pixels[i + 2] > 8) {
                localSdrUsable = true;
                break;
              }
            }
          }
        } catch (_) {
          localSdrUsable = false;
        } finally {
          if (probePm !== null) {
            try {
              await probePm.release();
            } catch (_) {
              // ignore
            }
            probePm = null;
          }
        }
      }

      // Probe 2: If local SDR works, check if AUTO/HDR decode also works and whether it's an iOS HDR screenshot
      let needLocalSdrConvert: boolean = false;
      if (localSdrUsable && src !== null) {
        let autoDecodeOk: boolean = true;
        try {
          autoPm = await src.createPixelMap({
            desiredDynamicRange: image.DecodingDynamicRange.AUTO,
            desiredSize: { width: 64, height: 64 }
          });
        } catch (_) {
          autoDecodeOk = false;
        } finally {
          if (autoPm !== null) {
            try {
              await autoPm.release();
            } catch (_) {
              // ignore
            }
            autoPm = null;
          }
        }

        let isHdrScreenshot: boolean = false;
        if (isHdr) {
          try {
            const comment: string = await src.getImageProperty(image.PropertyKey.USER_COMMENT);
            if (comment !== null && comment !== undefined && comment.toLowerCase().includes('screenshot')) {
              isHdrScreenshot = true;
            }
          } catch (_) {
            // No UserComment property; treat as normal camera HDR photo
          }
        }

        if (!autoDecodeOk || isHdrScreenshot) {
          needLocalSdrConvert = true;
        } else {
          // Normal SDR or dual-layer HDR camera HEIC: keep 100% lossless original HEIC!
          return null;
        }
      }

      // Read exact EXIF DateTimeOriginal & OffsetTimeOriginal from the original HEIC before converting
      let origExifDate: string | null = null;
      let origExifOffset: string | null = null;
      if (src !== null) {
        try {
          origExifDate = normalizeExifDateString(await src.getImageProperty(image.PropertyKey.DATE_TIME_ORIGINAL));
        } catch (_) {
          // ignore
        }
        if (origExifDate === null) {
          try {
            origExifDate = normalizeExifDateString(await src.getImageProperty(image.PropertyKey.DATE_TIME));
          } catch (_) {
            // ignore
          }
        }
        try {
          origExifOffset = normalizeExifOffsetString(await src.getImageProperty(image.PropertyKey.OFFSET_TIME_ORIGINAL));
        } catch (_) {
          // ignore
        }
      }

      packer = image.createImagePacker();
      const packOpts: image.PackingOption = {
        format: 'image/jpeg',
        quality: 95,
        desiredDynamicRange: image.PackingDynamicRange.SDR,
        needsPackProperties: false
      };

      let usedServerFallback: boolean = false;
      outFile = fileIo.openSync(
        targetJpgPath,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC
      );

      if (needLocalSdrConvert && src !== null) {
        fullPm = await src.createPixelMap({
          desiredDynamicRange: image.DecodingDynamicRange.SDR
        });
        await packer.packToFile(fullPm, outFile.fd, packOpts);
      } else {
        // Tier 2a: Huawei native HEIF decoder failed/blacked out -> try coordinator full-res HEIC->JPG first
        let wroteFullRes: boolean = false;
        if (fetchServerCompatJpg !== undefined) {
          const fullJpg: ArrayBuffer | null = await fetchServerCompatJpg();
          if (fullJpg !== null && fullJpg.byteLength >= 4) {
            const view: Uint8Array = new Uint8Array(fullJpg);
            if (view[0] === 0xff && view[1] === 0xd8) {
              fileIo.writeSync(outFile.fd, fullJpg);
              wroteFullRes = true;
              usedServerFallback = true;
            }
          }
        }
        if (!wroteFullRes) {
          // Tier 2b: Fall back to Immich server-rendered SDR preview
          const previewBytes: ArrayBuffer | null = await fetchFallbackPreview();
          if (previewBytes === null || previewBytes.byteLength <= 0) {
            return null;
          }
          previewSrc = image.createImageSource(previewBytes);
          await packer.packToFile(previewSrc, outFile.fd, packOpts);
          usedServerFallback = true;
        }
      }

      fileIo.closeSync(outFile);
      outFile = null;

      // Priority 1: exact DateTimeOriginal from original HEIC; Priority 2: server wall-clock without +8h double shift
      const localTzSec: number = localDeviceTzOffsetSeconds(canonicalTakenAtSec);
      const effectiveTzSec: number = (explicitTzOffsetSeconds !== null && Number.isFinite(explicitTzOffsetSeconds))
        ? explicitTzOffsetSeconds
        : ((Number.isFinite(tzOffsetSeconds) && tzOffsetSeconds !== 0) ? tzOffsetSeconds : localTzSec);
      const finalDtStr: string = origExifDate !== null
        ? origExifDate
        : (canonicalTakenAtSec >= 631152000
          ? formatExifWallClockFromEpoch(canonicalTakenAtSec, effectiveTzSec)
          : '');
      const finalTzStr: string = origExifOffset !== null
        ? origExifOffset
        : formatTzOffsetString(effectiveTzSec);

      if (finalDtStr.length === 19) {
        injectExifDateIntoJpegFile(targetJpgPath, finalDtStr, finalTzStr);
      }

      const stat: fileIo.Stat = fileIo.statSync(targetJpgPath);
      if (stat.size <= 0) {
        return null;
      }
      const sha1Hex: string = await this.computeSha1Hex(targetJpgPath);
      return new HdrHeicConvertResult(targetJpgPath, sha1Hex, stat.size, usedServerFallback);
    } catch (_) {
      try {
        if (fileIo.accessSync(targetJpgPath)) {
          fileIo.unlinkSync(targetJpgPath);
        }
      } catch (_) {
        // ignore
      }
      return null;
    } finally {
      if (outFile !== null) {
        try {
          fileIo.closeSync(outFile);
        } catch (_) {
          // ignore
        }
      }
      if (fullPm !== null) {
        try {
          await fullPm.release();
        } catch (_) {
          // ignore
        }
      }
      if (previewSrc !== null) {
        try {
          await previewSrc.release();
        } catch (_) {
          // ignore
        }
      }
      if (src !== null) {
        try {
          await src.release();
        } catch (_) {
          // ignore
        }
      }
      if (packer !== null) {
        try {
          await packer.release();
        } catch (_) {
          // ignore
        }
      }
    }
  }

  /**
   * Detects disguised image extensions via magic bytes (e.g. QQ/WeChat JPEG saved as .png)
   * and ensures JPEG images that lack EXIF DateTimeOriginal (including files with a stub APP1 header
   * stripped of capture dates by watermark/chat apps) receive the exact wall-clock DateTimeOriginal
   * before HarmonyOS MediaLibrary indexes them.
   */
  async ensureImageRealExtAndExif(
    filePath: string,
    currentExt: string,
    dlDir: string,
    assetId: string,
    patchExif: boolean,
    canonicalTakenAtSec: number,
    tzOffsetSeconds: number,
    explicitTzOffsetSeconds: number | null = null
  ): Promise<PreparedImageResult> {
    let finalPath: string = filePath;
    let finalExt: string = currentExt.toLowerCase();

    const sniffed: string | null = sniffRealImageExtension(filePath);
    if (sniffed !== null && sniffed !== finalExt) {
      const renamedPath: string = `${dlDir}/${assetId}.${sniffed}`;
      try {
        if (fileIo.accessSync(renamedPath)) {
          fileIo.unlinkSync(renamedPath);
        }
        fileIo.renameSync(filePath, renamedPath);
        finalPath = renamedPath;
        finalExt = sniffed;
      } catch (_) {
        // Keep original path if rename fails
      }
    }

    let exifPatched: boolean = false;
    if (patchExif && finalExt === 'jpg' && Number.isFinite(canonicalTakenAtSec) && canonicalTakenAtSec >= 631152000) {
      let src: image.ImageSource | null = null;
      try {
        src = image.createImageSource(finalPath);
        let existingDate: string | null = null;
        try {
          existingDate = normalizeExifDateString(await src.getImageProperty(image.PropertyKey.DATE_TIME_ORIGINAL));
        } catch (_) {
          existingDate = null;
        }
        if (existingDate === null) {
          const localTzSec: number = localDeviceTzOffsetSeconds(canonicalTakenAtSec);
          const effectiveTzSec: number = (explicitTzOffsetSeconds !== null && Number.isFinite(explicitTzOffsetSeconds))
            ? explicitTzOffsetSeconds
            : ((Number.isFinite(tzOffsetSeconds) && tzOffsetSeconds !== 0) ? tzOffsetSeconds : localTzSec);
          const dtStr: string = formatExifWallClockFromEpoch(canonicalTakenAtSec, effectiveTzSec);
          const tzStr: string = formatTzOffsetString(effectiveTzSec);

          // Release ImageSource before lossless APP1 rewrite if file has no EXIF APP1 yet
          await src.release();
          src = null;

          const insertedApp1: boolean = injectExifDateIntoJpegFile(finalPath, dtStr, tzStr);
          if (insertedApp1) {
            exifPatched = true;
          } else {
            // File already has an EXIF APP1 block (e.g. Make/Orientation stub without DateTimeOriginal);
            // update it in-place via HarmonyOS ImageSource.modifyImageProperty.
            src = image.createImageSource(finalPath);
            try {
              await src.modifyImageProperty(image.PropertyKey.DATE_TIME_ORIGINAL, dtStr);
              try {
                await src.modifyImageProperty(image.PropertyKey.DATE_TIME, dtStr);
              } catch (_) {
                // optional
              }
              try {
                await src.modifyImageProperty(image.PropertyKey.OFFSET_TIME_ORIGINAL, tzStr);
              } catch (_) {
                // optional
              }
              exifPatched = true;
            } catch (_) {
              exifPatched = false;
            }
          }
        }
      } catch (_) {
        // Best-effort EXIF check; keep original downloaded image
      } finally {
        if (src !== null) {
          try {
            await src.release();
          } catch (_) {
            // ignore
          }
        }
      }
    }

    if (exifPatched) {
      const stat: fileIo.Stat = fileIo.statSync(finalPath);
      const sha1Hex: string = await this.computeSha1Hex(finalPath);
      return new PreparedImageResult(finalPath, finalExt, sha1Hex, stat.size, true);
    }

    return new PreparedImageResult(finalPath, finalExt, null, 0, false);
  }

  /**
   * Exports the companion MP4 video stream of a HarmonyOS native Moving Photo (`PhotoSubtype.MOVING_PHOTO`)
   * to a sandbox temp file so it can be uploaded alongside the still image to Immich (`livePhotoVideoId`).
   */
  async exportMovingPhotoVideoToFile(
    asset: photoAccessHelper.PhotoAsset,
    targetMp4Path: string
  ): Promise<boolean> {
    let outFile: fileIo.File | null = null;
    try {
      const movingPhoto: photoAccessHelper.MovingPhoto | null =
        await new Promise<photoAccessHelper.MovingPhoto | null>((resolve: (mp: photoAccessHelper.MovingPhoto | null) => void) => {
          let settled: boolean = false;
          const finish = (mp: photoAccessHelper.MovingPhoto | null): void => {
            if (!settled) {
              settled = true;
              resolve(mp);
            }
          };
          const timerId: number = setTimeout(() => {
            finish(null);
          }, 15000);
          const handler: MovingPhotoDataHandler = new MovingPhotoDataHandler((mp: photoAccessHelper.MovingPhoto | null) => {
            clearTimeout(timerId);
            finish(mp);
          });
          const reqOpts: photoAccessHelper.RequestOptions = {
            deliveryMode: photoAccessHelper.DeliveryMode.HIGH_QUALITY_MODE
          };
          try {
            photoAccessHelper.MediaAssetManager.requestMovingPhoto(this.context, asset, reqOpts, handler)
              .catch(() => {
                clearTimeout(timerId);
                finish(null);
              });
          } catch (_) {
            clearTimeout(timerId);
            finish(null);
          }
        });

      if (movingPhoto === null) {
        return false;
      }

      const videoBuf: ArrayBuffer = await movingPhoto.requestContent(photoAccessHelper.ResourceType.VIDEO_RESOURCE);
      if (videoBuf === null || videoBuf === undefined || videoBuf.byteLength <= 16) {
        return false;
      }

      outFile = await fileIo.open(
        targetMp4Path,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.READ_WRITE | fileIo.OpenMode.TRUNC
      );
      let writtenTotal: number = 0;
      while (writtenTotal < videoBuf.byteLength) {
        const sliceBuf: ArrayBuffer = writtenTotal === 0 ? videoBuf : videoBuf.slice(writtenTotal);
        const written: number = await fileIo.write(outFile.fd, sliceBuf);
        if (written <= 0) {
          throw new Error(`short write exporting moving photo video (${writtenTotal}/${videoBuf.byteLength})`);
        }
        writtenTotal += written;
      }
      await fileIo.close(outFile);
      outFile = null;
      return true;
    } catch (_) {
      try {
        await fileIo.unlink(targetMp4Path);
      } catch (_) {
        // ignore
      }
      return false;
    } finally {
      if (outFile !== null) {
        try {
          await fileIo.close(outFile);
        } catch (_) {
          // ignore
        }
      }
    }
  }

  /**
   * Inserts a downloaded & verified asset into the HarmonyOS Media Library via MediaAssetChangeRequest.
   * When [liveVideoFilePath] is provided for an image, creates a native HarmonyOS Moving Photo
   * (`PhotoSubtype.MOVING_PHOTO` with both `IMAGE_RESOURCE` and `VIDEO_RESOURCE`).
   * If the system rejects the companion, fail the transfer without acknowledging a still.
   * When [deferAlbumLink] is true, returns the created PhotoAsset handle and matching target album name
   * without issuing a per-item MediaAlbumChangeRequest IPC, so SyncRunner can batch addAssets() per album.
   */
  async insertPulledAsset(
    item: PullAssetItemDto,
    downloadedFilePath: string,
    defaultAlbumName: string,
    deferAlbumLink: boolean = false,
    overrideExt: string | null = null,
    liveVideoFilePath: string | null = null
  ): Promise<InsertedAssetResult> {
    const helper: photoAccessHelper.PhotoAccessHelper = this.getHelper();
    const isVideo: boolean = item.media_type.toUpperCase() === 'VIDEO' ||
      item.mime_type.toLowerCase().startsWith('video/');
    const photoType: photoAccessHelper.PhotoType = isVideo
      ? photoAccessHelper.PhotoType.VIDEO
      : photoAccessHelper.PhotoType.IMAGE;
    const ext: string = (overrideExt !== null && overrideExt.trim().length > 0)
      ? overrideExt.trim().toLowerCase()
      : sanitizeExtension(item.original_filename, item.mime_type, isVideo);
    const title: string = extractBaseTitle(item.original_filename);
    const srcUri: string = fileUri.getUriFromPath(downloadedFilePath);

    let createdAsset: photoAccessHelper.PhotoAsset | null = null;
    let movingPhotoCreated: boolean = false;

    if (!isVideo && liveVideoFilePath !== null && liveVideoFilePath.length > 0) {
      try {
        if (fileIo.accessSync(liveVideoFilePath) && fileIo.statSync(liveVideoFilePath).size > 16) {
          const movingOptions: photoAccessHelper.CreateOptions = {
            title: title,
            subtype: photoAccessHelper.PhotoSubtype.MOVING_PHOTO
          };
          const movingRequest: photoAccessHelper.MediaAssetChangeRequest =
            photoAccessHelper.MediaAssetChangeRequest.createAssetRequest(
              this.context,
              photoAccessHelper.PhotoType.IMAGE,
              ext,
              movingOptions
            );
          const vidUri: string = fileUri.getUriFromPath(liveVideoFilePath);
          movingRequest.addResource(photoAccessHelper.ResourceType.IMAGE_RESOURCE, srcUri);
          movingRequest.addResource(photoAccessHelper.ResourceType.VIDEO_RESOURCE, vidUri);
          await helper.applyChanges(movingRequest);
          createdAsset = movingRequest.getAsset();
          movingPhotoCreated = true;
        }
      } catch (err) {
        throw new Error('实况照片写入失败: ' + String(err));
      }
      if (createdAsset === null) {
        throw new Error('实况照片伴生视频无效或写入失败');
      }
    }

    if (createdAsset === null) {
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
      assetRequest.addResource(resourceType, srcUri);
      await helper.applyChanges(assetRequest);
      createdAsset = assetRequest.getAsset();
    }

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
    const matchedAlbum: string | null = this.resolveMatchedUserAlbum(desiredAlbum);

    if (deferAlbumLink) {
      return new InsertedAssetResult(
        createdUri,
        actualModSec,
        matchedAlbum,
        matchedAlbum !== null ? createdAsset : null,
        movingPhotoCreated
      );
    }

    let addedAlbum: string | null = null;
    if (matchedAlbum !== null) {
      const linked: number = await this.addAssetsToUserAlbumBatch(matchedAlbum, [createdAsset]);
      if (linked > 0) {
        addedAlbum = matchedAlbum;
      }
    }

    return new InsertedAssetResult(createdUri, actualModSec, addedAlbum, null, movingPhotoCreated);
  }

  /**
   * Lists the set of asset URIs currently present inside a cached HarmonyOS User Album.
   */
  async listUserAlbumAssetUris(albumName: string): Promise<Set<string>> {
    const uris: Set<string> = new Set<string>();
    const resolved: string | null = this.resolveMatchedUserAlbum(albumName);
    if (resolved === null) {
      return uris;
    }
    const targetAlbum: photoAccessHelper.Album | undefined = this.userAlbumCache.get(resolved);
    if (targetAlbum === undefined) {
      return uris;
    }
    let fetchRes: photoAccessHelper.FetchResult<photoAccessHelper.PhotoAsset> | null = null;
    try {
      const pred: dataSharePredicates.DataSharePredicates = new dataSharePredicates.DataSharePredicates();
      fetchRes = await targetAlbum.getAssets({
        fetchColumns: [photoAccessHelper.PhotoKeys.URI],
        predicates: pred
      });
      if (fetchRes.getCount() > 0) {
        const objs: photoAccessHelper.PhotoAsset[] = await fetchRes.getAllObjects();
        for (let i: number = 0; i < objs.length; i++) {
          if (objs[i].uri) {
            uris.add(objs[i].uri);
          }
        }
      }
    } catch (_) {
      // best effort
    } finally {
      if (fetchRes !== null) {
        fetchRes.close();
      }
    }
    return uris;
  }

  /**
   * Adds multiple newly created PhotoAssets into a cached HarmonyOS User Album in a single Binder IPC.
   */
  async addAssetsToUserAlbumBatch(albumName: string, assets: photoAccessHelper.PhotoAsset[]): Promise<number> {
    const resolved: string | null = this.resolveMatchedUserAlbum(albumName);
    if (assets.length === 0 || resolved === null) {
      return 0;
    }
    const targetAlbum: photoAccessHelper.Album | undefined = this.userAlbumCache.get(resolved);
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

  /**
   * Triggers HarmonyOS's native single system confirmation dialog to trash the specified
   * local PhotoAssets (used for explicit user-approved cross-device pending cleanup).
   */
  async deleteLocalPhotoAssets(assets: photoAccessHelper.PhotoAsset[]): Promise<boolean> {
    if (assets.length === 0) {
      return true;
    }
    await photoAccessHelper.MediaAssetChangeRequest.deleteAssets(this.context, assets);
    return true;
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
