import { SyncSettings } from '../models/SyncModels';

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
  @State downloadConcurrency: number = 6;
  @State pullBatchSize: number = 100;
  @State maxRetries: number = 3;
  @State patchExif: boolean = true;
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
    this.keepScreenOn = s.keepScreenOn;
    this.syncAlbumsOnUpload = s.syncAlbumsOnUpload;
    this.defaultUnassignedAlbum = s.defaultUnassignedAlbum;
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
    next.keepScreenOn = this.keepScreenOn;
    next.syncAlbumsOnUpload = this.syncAlbumsOnUpload;
    next.defaultUnassignedAlbum = this.defaultUnassignedAlbum.trim() || 'Camera';
    this.onSave(next);
  }

  @Builder
  SliderRow(label: string, value: number, min: number, max: number, step: number, unit: string, onChange: (v: number) => void) {
    Column({ space: 4 }) {
      Row() {
        Text(label)
          .fontSize(14)
          .fontColor('#1E293B')
        Blank()
        Text(`${Math.round(value)}${unit}`)
          .fontSize(13)
          .fontWeight(FontWeight.Bold)
          .fontColor('#2563EB')
      }
      .width('100%')

      Slider({
        value: value,
        min: min,
        max: max,
        step: step,
        style: SliderStyle.OutSet
      })
        .blockColor('#2563EB')
        .selectedColor('#2563EB')
        .trackColor('#CBD5E1')
        .onChange((v: number) => onChange(v))
    }
    .width('100%')
  }

  @Builder
  SwitchRow(title: string, subtitle: string, isOn: boolean, onChange: (v: boolean) => void) {
    Row({ space: 12 }) {
      Column({ space: 2 }) {
        Text(title)
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#0F172A')
        Text(subtitle)
          .fontSize(12)
          .fontColor('#64748B')
          .lineHeight(17)
      }
      .layoutWeight(1)
      .alignItems(HorizontalAlign.Start)

      Toggle({ type: ToggleType.Switch, isOn: isOn })
        .selectedColor('#2563EB')
        .onChange((checked: boolean) => onChange(checked))
    }
    .width('100%')
    .alignItems(VerticalAlign.Center)
  }

  build() {
    Scroll() {
      Column({ space: 14 }) {
        // Server Connection Section
        Column({ space: 12 }) {
          Text('协调服务连接')
            .fontSize(16)
            .fontWeight(FontWeight.Bold)
            .fontColor('#0F172A')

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

          this.SliderRow('SHA-1 并发路数', this.hashConcurrency, 1, 8, 1, ' 路', (v: number) => {
            this.hashConcurrency = v;
          })
          this.SliderRow('小文件上传并发', this.smallUploadConcurrency, 1, 12, 1, ' 路', (v: number) => {
            this.smallUploadConcurrency = v;
          })
          this.SliderRow('大视频上传并发', this.largeUploadConcurrency, 1, 4, 1, ' 路', (v: number) => {
            this.largeUploadConcurrency = v;
          })
          this.SliderRow('拉取下载并发', this.downloadConcurrency, 1, 12, 1, ' 路', (v: number) => {
            this.downloadConcurrency = v;
          })
          this.SliderRow('单次拉取批次大小', this.pullBatchSize, 20, 300, 20, ' 项', (v: number) => {
            this.pullBatchSize = v;
          })
          this.SliderRow('单文件失败重试次数', this.maxRetries, 0, 5, 1, ' 次', (v: number) => {
            this.maxRetries = v;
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

          this.SwitchRow(
            '无 EXIF 图片自动无损补写拍摄时间',
            '拉取缺失 EXIF 的 JPEG/PNG（微信、QQ、截屏等）时，由服务端动态无损注入拍摄时间，不重编码画质。',
            this.patchExif,
            (v: boolean) => {
              this.patchExif = v;
            }
          )

          this.SwitchRow(
            '上传时携带鸿蒙用户相册名称',
            '将本机用户相册名称上报至服务端，便于跨设备保持一致的相册归类。',
            this.syncAlbumsOnUpload,
            (v: boolean) => {
              this.syncAlbumsOnUpload = v;
            }
          )

          this.SwitchRow(
            '同步期间保持屏幕常亮',
            '避免前台长时间批量同步时锁屏导致系统中断网络或媒体写入。',
            this.keepScreenOn,
            (v: boolean) => {
              this.keepScreenOn = v;
            }
          )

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
