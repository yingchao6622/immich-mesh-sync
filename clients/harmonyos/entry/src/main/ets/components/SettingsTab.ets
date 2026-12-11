import { pasteboard } from '@kit.BasicServicesKit';
import { promptAction } from '@kit.ArkUI';
import { SyncSettings } from '../models/SyncModels';

interface ParsedPairing {
  url: string;
  token: string;
}

function parsePairingPayload(raw: string): ParsedPairing | null {
  const text: string = raw.trim();
  if (text.length === 0) {
    return null;
  }
  if (text.toLowerCase().startsWith('immich-mesh-sync://')) {
    const qIdx: number = text.indexOf('?');
    if (qIdx >= 0) {
      const query: string = text.substring(qIdx + 1);
      const pairs: string[] = query.split('&');
      let parsedUrl: string = '';
      let parsedToken: string = '';
      for (let i: number = 0; i < pairs.length; i++) {
        const kv: string = pairs[i];
        const eqIdx: number = kv.indexOf('=');
        if (eqIdx <= 0) {
          continue;
        }
        const k: string = kv.substring(0, eqIdx).trim();
        let v: string = kv.substring(eqIdx + 1);
        try {
          v = decodeURIComponent(v.replace(/\+/g, ' '));
        } catch (_e) {
        }
        if (k === 'url') {
          parsedUrl = v.trim();
        } else if (k === 'token') {
          parsedToken = v.trim();
        }
      }
      if (parsedUrl.length > 0 || parsedToken.length > 0) {
        return { url: parsedUrl, token: parsedToken };
      }
    }
  }
  if (text.startsWith('{') && text.endsWith('}')) {
    try {
      const obj: Record<string, string> = JSON.parse(text) as Record<string, string>;
      const u: string = (obj['url'] ?? obj['serverUrl'] ?? '').trim();
      const t: string = (obj['token'] ?? obj['syncToken'] ?? '').trim();
      if (u.length > 0 || t.length > 0) {
        return { url: u, token: t };
      }
    } catch (_e) {
    }
  }
  return null;
}

@Component
struct SettingSliderRow {
  @Prop label: string = '';
  @Prop value: number = 0;
  @Prop min: number = 0;
  @Prop max: number = 10;
  @Prop step: number = 1;
  @Prop unit: string = '';
  onValueChange: (v: number) => void = () => {};

  build() {
    Column({ space: 4 }) {
      Row() {
        Text(this.label)
          .fontSize(14)
          .fontColor('#1E293B')
        Blank()
        Text(`${Math.round(this.value)}${this.unit}`)
          .fontSize(13)
          .fontWeight(FontWeight.Bold)
          .fontColor('#2563EB')
      }
      .width('100%')

      Slider({
        value: this.value,
        min: this.min,
        max: this.max,
        step: this.step,
        style: SliderStyle.OutSet
      })
        .blockColor('#2563EB')
        .selectedColor('#2563EB')
        .trackColor('#CBD5E1')
        .onChange((v: number) => this.onValueChange(v))
    }
    .width('100%')
  }
}

@Component
struct SettingSwitchRow {
  @Prop title: string = '';
  @Prop subtitle: string = '';
  @Prop isOn: boolean = false;
  onToggleChange: (v: boolean) => void = () => {};

  build() {
    Row({ space: 12 }) {
      Column({ space: 2 }) {
        Text(this.title)
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#0F172A')
        Text(this.subtitle)
          .fontSize(12)
          .fontColor('#64748B')
          .lineHeight(17)
      }
      .layoutWeight(1)
      .alignItems(HorizontalAlign.Start)

      Toggle({ type: ToggleType.Switch, isOn: this.isOn })
        .selectedColor('#2563EB')
        .onChange((checked: boolean) => this.onToggleChange(checked))
    }
    .width('100%')
    .alignItems(VerticalAlign.Center)
  }
}

@Component
export struct SettingsTab {
  @Prop @Watch('onInitialSettingsChange') initialSettings: SyncSettings = new SyncSettings();
  @Prop isBusy: boolean = false;
  onSave: (updated: SyncSettings) => void = () => {};

  @State serverUrl: string = '';
  @State syncToken: string = '';
  @State deviceId: string = '';
  @State deviceName: string = '';
  @State hashConcurrency: number = 4;
  @State smallUploadConcurrency: number = 6;
  @State largeUploadConcurrency: number = 2;
  @State downloadConcurrency: number = 8;
  @State pullBatchSize: number = 100;
  @State maxRetries: number = 3;
  @State patchExif: boolean = true;
  @State convertHdrHeicToSdrJpg: boolean = true;
  @State keepScreenOn: boolean = true;
  @State syncAlbumsOnUpload: boolean = true;
  @State defaultUnassignedAlbum: string = 'Camera';

  aboutToAppear(): void {
    this.syncFromProp(this.initialSettings);
  }

  onInitialSettingsChange(): void {
    this.syncFromProp(this.initialSettings);
  }

  private syncFromProp(s: SyncSettings): void {
    this.serverUrl = s.serverUrl;
    this.syncToken = s.syncToken;
    this.deviceId = s.deviceId;
    this.deviceName = s.deviceName;
    this.hashConcurrency = s.hashConcurrency;
    this.smallUploadConcurrency = s.smallUploadConcurrency;
    this.largeUploadConcurrency = s.largeUploadConcurrency;
    this.downloadConcurrency = s.downloadConcurrency;
    this.pullBatchSize = s.pullBatchSize;
    this.maxRetries = s.maxRetries;
    this.patchExif = s.patchExifForNonExifImages;
    this.convertHdrHeicToSdrJpg = s.convertHdrHeicToSdrJpg;
    this.keepScreenOn = s.keepScreenOn;
    this.syncAlbumsOnUpload = s.syncAlbumsOnUpload;
    this.defaultUnassignedAlbum = s.defaultUnassignedAlbum;
  }

  private showToast(msg: string): void {
    try {
      promptAction.showToast({ message: msg, duration: 2200 });
    } catch (_e) {
    }
  }

  private applyPairingFromPasteboard(): void {
    try {
      pasteboard.getSystemPasteboard().getData().then((data: pasteboard.PasteData) => {
        const plainText: string = data.getPrimaryText() ?? '';
        const parsed: ParsedPairing | null = parsePairingPayload(plainText);
        if (parsed !== null) {
          if (parsed.url.length > 0) {
            this.serverUrl = parsed.url;
          }
          if (parsed.token.length > 0) {
            this.syncToken = parsed.token;
          }
          this.showToast('已从剪贴板一键填入配对配置，点击底部「保存设置」即可生效');
        } else {
          this.showToast('剪贴板未检测到配对串（请在 Web 控制台点击「复制手机配对串」）');
        }
      }).catch(() => {
        this.showToast('读取剪贴板失败');
      });
    } catch (_e) {
      this.showToast('读取剪贴板失败');
    }
  }

  private commitSave(): void {
    const next: SyncSettings = this.initialSettings.clone();
    next.serverUrl = this.serverUrl.trim();
    next.syncToken = this.syncToken.trim();
    next.deviceId = this.deviceId.trim();
    next.deviceName = this.deviceName.trim() || 'HarmonyOS';
    next.hashConcurrency = Math.round(this.hashConcurrency);
    next.smallUploadConcurrency = Math.round(this.smallUploadConcurrency);
    next.largeUploadConcurrency = Math.round(this.largeUploadConcurrency);
    next.downloadConcurrency = Math.round(this.downloadConcurrency);
    next.pullBatchSize = Math.round(this.pullBatchSize);
    next.maxRetries = Math.round(this.maxRetries);
    next.patchExifForNonExifImages = this.patchExif;
    next.convertHdrHeicToSdrJpg = this.convertHdrHeicToSdrJpg;
    next.keepScreenOn = this.keepScreenOn;
    next.syncAlbumsOnUpload = this.syncAlbumsOnUpload;
    next.defaultUnassignedAlbum = this.defaultUnassignedAlbum.trim() || 'Camera';
    this.onSave(next);
  }

  build() {
    Scroll() {
      Column({ space: 14 }) {
        // Server Connection Section
        Column({ space: 12 }) {
          Row() {
            Text('协调服务连接')
              .fontSize(16)
              .fontWeight(FontWeight.Bold)
              .fontColor('#0F172A')
            Blank()
            PasteButton({ text: PasteDescription.PASTE })
              .height(30)
              .fontSize(12)
              .backgroundColor('#EFF6FF')
              .fontColor('#2563EB')
              .enabled(!this.isBusy)
              .onClick((_event: ClickEvent, result: PasteButtonOnClickResult) => {
                if (result === PasteButtonOnClickResult.SUCCESS) {
                  this.applyPairingFromPasteboard();
                } else {
                  this.showToast('剪贴板授权未通过');
                }
              })
          }
          .width('100%')
          .alignItems(VerticalAlign.Center)

          Column({ space: 4 }) {
            Text('协调服务地址 (Coordinator URL)')
              .fontSize(13)
              .fontColor('#475569')
            TextInput({ text: this.serverUrl, placeholder: 'http://192.168.1.100:8090' })
              .height(42)
              .backgroundColor('#F8FAFC')
              .borderRadius(10)
              .onChange((val: string) => {
                this.serverUrl = val;
              })
          }
          .width('100%')
          .alignItems(HorizontalAlign.Start)

          Column({ space: 4 }) {
            Text('同步密钥 (SYNC_TOKEN)')
              .fontSize(13)
              .fontColor('#475569')
            TextInput({ text: this.syncToken, placeholder: '输入服务端 SYNC_TOKEN' })
              .type(InputType.Password)
              .showPasswordIcon(true)
              .height(42)
              .backgroundColor('#F8FAFC')
              .borderRadius(10)
              .onChange((val: string) => {
                this.syncToken = val;
              })
          }
          .width('100%')
          .alignItems(HorizontalAlign.Start)

          Column({ space: 4 }) {
            Text('本机显示名称')
              .fontSize(13)
              .fontColor('#475569')
            TextInput({ text: this.deviceName, placeholder: '例如：Mate 70 Pro' })
              .height(42)
              .backgroundColor('#F8FAFC')
              .borderRadius(10)
              .onChange((val: string) => {
                this.deviceName = val;
              })
          }
          .width('100%')
          .alignItems(HorizontalAlign.Start)

          Row() {
            Text('设备唯一 ID')
              .fontSize(12)
              .fontColor('#64748B')
            Blank()
            Text(this.deviceId)
              .fontSize(12)
              .fontFamily('monospace')
              .fontColor('#334155')
          }
          .width('100%')
          .padding({ top: 4 })
        }
        .width('100%')
        .padding(16)
        .backgroundColor(Color.White)
        .borderRadius(16)
        .alignItems(HorizontalAlign.Start)

        // Concurrency & Performance Section
        Column({ space: 12 }) {
          Text('并发与传输参数')
            .fontSize(16)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')

          SettingSliderRow({
            label: 'SHA-1 并发路数',
            value: this.hashConcurrency,
            min: 1,
            max: 8,
            step: 1,
            unit: ' 路',
            onValueChange: (v: number) => {
              this.hashConcurrency = v;
            }
          })
          SettingSliderRow({
            label: '小文件上传并发',
            value: this.smallUploadConcurrency,
            min: 1,
            max: 12,
            step: 1,
            unit: ' 路',
            onValueChange: (v: number) => {
              this.smallUploadConcurrency = v;
            }
          })
          SettingSliderRow({
            label: '大视频上传并发',
            value: this.largeUploadConcurrency,
            min: 1,
            max: 4,
            step: 1,
            unit: ' 路',
            onValueChange: (v: number) => {
              this.largeUploadConcurrency = v;
            }
          })
          SettingSliderRow({
            label: '拉取下载并发',
            value: this.downloadConcurrency,
            min: 1,
            max: 16,
            step: 1,
            unit: ' 路',
            onValueChange: (v: number) => {
              this.downloadConcurrency = v;
            }
          })
          SettingSliderRow({
            label: '单次拉取批次大小',
            value: this.pullBatchSize,
            min: 20,
            max: 300,
            step: 20,
            unit: ' 项',
            onValueChange: (v: number) => {
              this.pullBatchSize = v;
            }
          })
          SettingSliderRow({
            label: '单文件失败重试次数',
            value: this.maxRetries,
            min: 0,
            max: 5,
            step: 1,
            unit: ' 次',
            onValueChange: (v: number) => {
              this.maxRetries = v;
            }
          })
        }
        .width('100%')
        .padding(16)
        .backgroundColor(Color.White)
        .borderRadius(16)
        .alignItems(HorizontalAlign.Start)

        // EXIF & Album Behavior Section
        Column({ space: 14 }) {
          Text('相册与 EXIF 策略')
            .fontSize(16)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')

          SettingSwitchRow({
            title: '无 EXIF 图片自动无损补写拍摄时间',
            subtitle: '拉取缺失 EXIF 的 JPEG/PNG（微信、QQ、截屏等）时，由服务端动态无损注入拍摄时间，不重编码画质。',
            isOn: this.patchExif,
            onToggleChange: (v: boolean) => {
              this.patchExif = v;
            }
          })

          SettingSwitchRow({
            title: '不兼容 HEIC 自动探测转 JPG（防黑屏）',
            subtitle: '自动检测鸿蒙无法解码的 HEIC（如部分 iPhone 截图/异常编码 HEIF）并转兼容 JPG（保留拍摄时间）；正常拍照 SDR/HDR HEIC 保持原图不变。',
            isOn: this.convertHdrHeicToSdrJpg,
            onToggleChange: (v: boolean) => {
              this.convertHdrHeicToSdrJpg = v;
            }
          })

          SettingSwitchRow({
            title: '上传时携带鸿蒙用户相册名称',
            subtitle: '将本机用户相册名称上报至服务端，便于跨设备保持一致的相册归类。',
            isOn: this.syncAlbumsOnUpload,
            onToggleChange: (v: boolean) => {
              this.syncAlbumsOnUpload = v;
            }
          })

          SettingSwitchRow({
            title: '同步期间保持屏幕常亮',
            subtitle: '避免前台长时间批量同步时锁屏导致系统中断网络或媒体写入。',
            isOn: this.keepScreenOn,
            onToggleChange: (v: boolean) => {
              this.keepScreenOn = v;
            }
          })

          Column({ space: 4 }) {
            Text('未分类照片默认归属相册名')
              .fontSize(13)
              .fontColor('#475569')
            TextInput({ text: this.defaultUnassignedAlbum, placeholder: 'Camera' })
              .height(42)
              .backgroundColor('#F8FAFC')
              .borderRadius(10)
              .onChange((val: string) => {
                this.defaultUnassignedAlbum = val;
              })
          }
          .width('100%')
          .alignItems(HorizontalAlign.Start)
        }
        .width('100%')
        .padding(16)
        .backgroundColor(Color.White)
        .borderRadius(16)
        .alignItems(HorizontalAlign.Start)

        Button('保存设置')
          .width('100%')
          .height(46)
          .type(ButtonType.Capsule)
          .backgroundColor('#2563EB')
          .fontColor(Color.White)
          .fontWeight(FontWeight.Medium)
          .enabled(!this.isBusy)
          .onClick(() => this.commitSave())
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 12, bottom: 28 })
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
    .scrollBar(BarState.Off)
  }
}
