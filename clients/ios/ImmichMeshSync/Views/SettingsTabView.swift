import SwiftUI

struct SettingsTabView: View {
    @ObservedObject var runner: SyncRunner
    @State private var showToken = false

    private var settingsBinding: Binding<SyncSettings> {
        Binding(
            get: { runner.settings },
            set: { runner.saveSettings($0) }
        )
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("协调服务连接") {
                    TextField("Coordinator 地址", text: settingsBinding.serverUrl)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()

                    HStack {
                        if showToken {
                            TextField("SYNC_TOKEN", text: settingsBinding.syncToken)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        } else {
                            SecureField("SYNC_TOKEN", text: settingsBinding.syncToken)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }
                        Button {
                            showToken.toggle()
                        } label: {
                            Image(systemName: showToken ? "eye.slash" : "eye")
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }

                    TextField("设备名称", text: settingsBinding.deviceName)

                    HStack {
                        Text("设备 ID")
                            .foregroundStyle(.secondary)
                        Spacer()
                        Text(runner.settings.deviceId)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                    }
                }

                Section("并发与传输性能") {
                    Stepper("SHA-1 哈希并发：\(runner.settings.hashConcurrency)", value: settingsBinding.hashConcurrency, in: 2...12)
                    Stepper("小文件上传并发：\(runner.settings.smallUploadConcurrency)", value: settingsBinding.smallUploadConcurrency, in: 2...16)
                    Stepper("大视频上传并发：\(runner.settings.largeUploadConcurrency)", value: settingsBinding.largeUploadConcurrency, in: 1...4)
                    Stepper("拉取下载并发：\(runner.settings.downloadConcurrency)", value: settingsBinding.downloadConcurrency, in: 2...16)
                    Stepper("拉取批次大小：\(runner.settings.pullBatchSize)", value: settingsBinding.pullBatchSize, in: 20...500, step: 20)
                    Stepper("大文件分流阈值：\(runner.settings.largeFileThresholdMb) MB", value: settingsBinding.largeFileThresholdMb, in: 10...500, step: 10)
                    Stepper("单文件失败重试：\(runner.settings.maxRetries) 次", value: settingsBinding.maxRetries, in: 0...5)
                }

                Section("相册与 EXIF 策略") {
                    Toggle("无损补写缺失 EXIF 拍摄时间", isOn: settingsBinding.patchExifForNonExifJpeg)
                    Toggle("上传时保留本机相册名", isOn: settingsBinding.syncAlbumsOnUpload)
                    TextField("未归类默认相册名", text: settingsBinding.defaultUnassignedAlbum)
                    Toggle("同步时保持屏幕常亮", isOn: settingsBinding.keepScreenOn)
                }

                Section("关于") {
                    HStack {
                        Text("客户端版本")
                        Spacer()
                        Text("iOS Native v0.8.0")
                            .foregroundStyle(.secondary)
                    }
                    HStack {
                        Text("协议版本")
                        Spacer()
                        Text("Coordinator v1 (PhotoKit)")
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.inline)
        }
    }
}
