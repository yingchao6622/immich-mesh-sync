import SwiftUI

enum AppTab: Hashable {
    case sync
    case preview
    case logs
    case settings
}

@main
struct ImmichMeshSyncApp: App {
    @StateObject private var runner = SyncRunner()
    @State private var selectedTab: AppTab = .sync
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            TabView(selection: $selectedTab) {
                SyncTabView(
                    runner: runner,
                    onJumpToPreview: { selectedTab = .preview }
                )
                .tabItem {
                    Label("同步", systemImage: "arrow.triangle.2.circlepath")
                }
                .tag(AppTab.sync)

                PreviewTabView(
                    runner: runner,
                    onStartSync: {
                        selectedTab = .sync
                        runner.triggerSync(useExistingPlan: true)
                    }
                )
                .tabItem {
                    Label("预览", systemImage: "photo.on.rectangle.angled")
                }
                .tag(AppTab.preview)

                LogsTabView(runner: runner)
                    .tabItem {
                        Label("日志", systemImage: "terminal")
                    }
                    .tag(AppTab.logs)

                SettingsTabView(runner: runner)
                    .tabItem {
                        Label("设置", systemImage: "gearshape")
                    }
                    .tag(AppTab.settings)
            }
            .onChange(of: scenePhase) { newPhase in
                if newPhase == .active {
                    runner.refreshPhotoAuthStatus()
                }
            }
            .alert(
                "删除熔断确认",
                isPresented: Binding(
                    get: { runner.pendingDeleteConfirm != nil },
                    set: { shown in
                        if !shown, let pending = runner.pendingDeleteConfirm {
                            pending.resolve(false)
                        }
                    }
                ),
                presenting: runner.pendingDeleteConfirm
            ) { pending in
                Button("跳过本次归档", role: .cancel) {
                    pending.resolve(false)
                }
                Button("确认归档至留存相册", role: .destructive) {
                    pending.resolve(true)
                }
            } message: { pending in
                Text(
                    "检测到本机已删除 \(pending.count) 张照片（\(pending.reason ?? "触发安全阈值")）。确认后仅会归档移入 Immich 留存相册，绝不会物理删除原图。"
                )
            }
        }
    }
}
