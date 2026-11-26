import Photos
import SwiftUI
import UIKit

struct SyncTabView: View {
    @ObservedObject var runner: SyncRunner
    let onJumpToPreview: () -> Void

    @State private var showFailedItems = false

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 14) {
                    permissionCard
                    progressCard
                    statsGrid
                    actionButtonsCard
                    toolsCard
                    if !runner.progress.failedItems.isEmpty {
                        failedItemsCard
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
            .background(Color(.systemGroupedBackground))
            .navigationTitle("Immich Mesh Sync")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    @ViewBuilder
    private var permissionCard: some View {
        let status = runner.photoAuthStatus
        if status != .authorized {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Image(systemName: status == .limited ? "exclamationmark.triangle.fill" : "photo.badge.plus")
                        .foregroundStyle(status == .limited ? .orange : .blue)
                    Text(status == .limited ? "当前为受限相册访问" : "需要授予相册完整权限")
                        .font(.subheadline.weight(.semibold))
                    Spacer()
                }
                Text(
                    status == .limited
                        ? "全量镜像同步需要读取和写入整个 iOS 图库，建议前往系统设置改为「完全访问」。"
                        : "首次同步前请允许访问本机照片和视频，支持自动按拍摄时间升序入库与相册归类。"
                )
                .font(.caption)
                .foregroundStyle(.secondary)

                HStack(spacing: 10) {
                    if status == .notDetermined {
                        Button("授予相册权限") {
                            runner.requestPhotoPermissions()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    } else {
                        Button("前往系统设置") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                }
            }
            .padding(14)
            .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
        }
    }

    private var progressCard: some View {
        let p = runner.progress
        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(p.runState.rawValue, systemImage: stateIcon(for: p.runState))
                    .font(.headline)
                    .foregroundStyle(stateColor(for: p.runState))
                Spacer()
                if p.speedBytesPerSec > 1.0 {
                    Text(Formatters.formatSpeed(p.speedBytesPerSec))
                        .font(.caption.monospacedDigit().weight(.semibold))
                        .foregroundStyle(.blue)
                }
            }

            Text(p.phase)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .lineLimit(2)

            if p.total > 0 {
                ProgressView(value: Double(min(p.current, p.total)), total: Double(p.total))
                    .tint(.blue)
                HStack {
                    Text("\(p.current) / \(p.total)")
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                    Spacer()
                    if p.bytesTransferred > 0 {
                        Text("已传输 \(Formatters.formatBytes(p.bytesTransferred))")
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(.secondary)
                    }
                }
            } else if runner.isScanning || runner.isSyncRunning {
                ProgressView()
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            if runner.isSyncRunning {
                HStack(spacing: 10) {
                    Button {
                        runner.togglePause()
                    } label: {
                        Label(
                            runner.isPausedRequested ? "继续同步" : "暂停",
                            systemImage: runner.isPausedRequested ? "play.fill" : "pause.fill"
                        )
                        .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)

                    Button(role: .destructive) {
                        runner.cancelSync()
                    } label: {
                        Label("安全停止", systemImage: "stop.fill")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                }
                .padding(.top, 2)
            }
        }
        .padding(16)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
    }

    private var statsGrid: some View {
        let p = runner.progress
        return LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
            StatTileView(title: "已上传", value: p.uploadedCount, icon: "icloud.and.arrow.up", tint: .blue)
            StatTileView(title: "秒传关联", value: p.linkedCount, icon: "link", tint: .teal)
            StatTileView(title: "已拉取", value: p.pulledCount, icon: "icloud.and.arrow.down", tint: .green)
            StatTileView(title: "已留存", value: p.archivedCount, icon: "archivebox", tint: .orange)
        }
    }

    private var actionButtonsCard: some View {
        VStack(spacing: 10) {
            Button {
                runner.triggerScanPreview {
                    onJumpToPreview()
                }
            } label: {
                Label("只读扫描并预览相册", systemImage: "eye")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .disabled(runner.isBusy || runner.settings.syncToken.trimmingCharacters(in: .whitespaces).isEmpty)

            Button {
                runner.triggerSync(useExistingPlan: false)
            } label: {
                Label("一键全量镜像同步", systemImage: "arrow.triangle.2.circlepath.circle")
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 4)
            }
            .buttonStyle(.bordered)
            .disabled(runner.isBusy || runner.settings.syncToken.trimmingCharacters(in: .whitespaces).isEmpty)

            if runner.settings.syncToken.trimmingCharacters(in: .whitespaces).isEmpty {
                Text("请先在「设置」中填写 Coordinator 地址与 SYNC_TOKEN")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        }
        .padding(14)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
    }

    private var toolsCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("协调服务工具")
                .font(.subheadline.weight(.semibold))
            HStack(spacing: 10) {
                Button {
                    runner.checkHealth()
                } label: {
                    Label("健康检查", systemImage: "heart.text.square")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(runner.isBusy)

                Button {
                    runner.bootstrapImmich()
                } label: {
                    Label("引导导入 Immich", systemImage: "tray.and.arrow.down")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(runner.isBusy)
            }

            if let health = runner.healthInfo {
                VStack(alignment: .leading, spacing: 3) {
                    Text("状态：\(health.status) · Immich \(health.immichVersion ?? "未知")（\(health.immichReachable ? "已连通" : "不可达")）")
                    Text("已追踪云端资产：\(health.trackedAssets) 项")
                }
                .font(.caption)
                .foregroundStyle(.secondary)
                .padding(.top, 2)
            }
        }
        .padding(14)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
    }

    private var failedItemsCard: some View {
        DisclosureGroup(
            "失败已跳过保护（\(runner.progress.failedItems.count) 项）",
            isExpanded: $showFailedItems
        ) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(runner.progress.failedItems.prefix(50)) { item in
                    VStack(alignment: .leading, spacing: 2) {
                        Text("[\(item.direction)] \(item.filename)")
                            .font(.caption.weight(.semibold))
                        Text(item.error)
                            .font(.caption2)
                            .foregroundStyle(.red)
                    }
                    Divider()
                }
            }
            .padding(.top, 6)
        }
        .padding(14)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
    }

    private func stateIcon(for state: SyncRunState) -> String {
        switch state {
        case .idle: return "checkmark.circle"
        case .scanning: return "magnifyingglass"
        case .running: return "arrow.triangle.2.circlepath"
        case .paused: return "pause.circle.fill"
        case .completed: return "checkmark.seal.fill"
        case .cancelled: return "stop.circle.fill"
        case .failed: return "exclamationmark.octagon.fill"
        }
    }

    private func stateColor(for state: SyncRunState) -> Color {
        switch state {
        case .idle: return .primary
        case .scanning, .running: return .blue
        case .paused: return .orange
        case .completed: return .green
        case .cancelled: return .secondary
        case .failed: return .red
        }
    }
}

private struct StatTileView: View {
    let title: String
    let value: Int
    let icon: String
    let tint: Color

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .font(.title3)
                .foregroundStyle(tint)
                .frame(width: 28)
            VStack(alignment: .leading, spacing: 2) {
                Text("\(value)")
                    .font(.title3.monospacedDigit().weight(.bold))
                Text(title)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
        }
        .padding(12)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 14))
    }
}
