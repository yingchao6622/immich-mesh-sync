import { LogEntry } from '../models/SyncModels';

@Component
export struct LogsTab {
  @Prop logs: LogEntry[] = [];
  onClearLogs: () => void = () => {};

  build() {
    Column() {
      Row() {
        Text(`运行日志（${this.logs.length} 条）`)
          .fontSize(16)
          .fontWeight(FontWeight.Bold)
          .fontColor('#0F172A')
        Blank()
        Button('清空')
          .height(32)
          .fontSize(13)
          .type(ButtonType.Capsule)
          .backgroundColor('#E2E8F0')
          .fontColor('#334155')
          .onClick(() => this.onClearLogs())
      }
      .width('100%')
      .padding({ left: 16, right: 16, top: 12, bottom: 10 })
      .backgroundColor(Color.White)

      if (this.logs.length === 0) {
        Column({ space: 8 }) {
          Text('暂无同步日志')
            .fontSize(15)
            .fontColor('#64748B')
          Text('点击「扫描并预览差异」或「测试连接」后，这里会实时输出详细步骤。')
            .fontSize(13)
            .fontColor('#94A3B8')
            .textAlign(TextAlign.Center)
        }
        .width('100%')
        .layoutWeight(1)
        .justifyContent(FlexAlign.Center)
        .padding(24)
      } else {
        List({ space: 6 }) {
          ForEach(this.logs, (entry: LogEntry) => {
            ListItem() {
              Row({ space: 8 }) {
                Text(entry.timeText)
                  .fontSize(11)
                  .fontColor('#64748B')
                  .fontFamily('monospace')
                  .width(62)
                Text(entry.message)
                  .fontSize(13)
                  .fontColor('#1E293B')
                  .layoutWeight(1)
                  .lineHeight(18)
              }
              .width('100%')
              .padding({ left: 12, right: 12, top: 8, bottom: 8 })
              .backgroundColor(Color.White)
              .borderRadius(10)
              .alignItems(VerticalAlign.Top)
            }
          }, (entry: LogEntry) => `${entry.id}`)
        }
        .width('100%')
        .layoutWeight(1)
        .padding({ left: 12, right: 12, top: 10, bottom: 16 })
      }
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#F1F5F9')
  }
}
