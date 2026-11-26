import SwiftUI

private enum PreviewRoute: Hashable {
    case cloudAlbum(PullAlbumSummaryDto)
    case localAlbum(LocalAlbumSummary)
    case deletedCandidates
}

private enum LightboxItem: Identifiable {
    case remote(PullAssetItemDto, targetAlbum: String)
    case local(LocalMediaItem)
    case deleted(DeletedCandidateDto)

    var id: String {
        switch self {
        case .remote(let item, _): return "r:\(item.immichAssetId)"
        case .local(let item): return "l:\(item.localId)"
        case .deleted(let item): return "d:\(item.id)"
        }
    }
}

struct PreviewTabView: View {
    @ObservedObject var runner: SyncRunner
    let onStartSync: () -> Void

    @State private var path = NavigationPath()
    @State private var lightbox: LightboxItem?
    @State private var cachedApiKey: String = ""
    @State private var thumbLoader: ThumbnailLoader?
    @State private var previewApi: CoordinatorApi?

    private func ensureLoader() -> (CoordinatorApi, ThumbnailLoader) {
        let key = "\(runner.settings.serverUrl)|\(runner.settings.syncToken)"
        if let api = previewApi, let loader = thumbLoader, key == cachedApiKey {
            return (api, loader)
        }
        let api = CoordinatorApi(
            baseUrl: runner.settings.serverUrl,
            token: runner.settings.syncToken,
            maxConcurrency: 12
        )
        let loader = ThumbnailLoader(api: api)
        DispatchQueue.main.async {
            self.cachedApiKey = key
            self.previewApi = api
            self.thumbLoader = loader
        }
        return (api, loader)
    }

    var body: some View {
        NavigationStack(path: $path) {
            Group {
                if let plan = runner.syncPlan {
                    let (api, loader) = ensureLoader()
                    overviewContent(plan: plan, api: api, loader: loader)
                } else {
                    emptyStateView
                }
            }
            .navigationTitle("相册同步预览")
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(for: PreviewRoute.self) { route in
                let (api, loader) = ensureLoader()
                switch route {
                case .cloudAlbum(let album):
                    CloudAlbumDetailView(
                        album: album,
                        runner: runner,
                        api: api,
                        loader: loader,
                        onSelectItem: { item, target in
                            lightbox = .remote(item, targetAlbum: target)
                        }
                    )
                case .localAlbum(let album):
                    LocalAlbumDetailView(
                        album: album,
                        loader: loader,
                        onSelectItem: { item in
                            lightbox = .local(item)
                        }
                    )
                case .deletedCandidates:
                    if let plan = runner.syncPlan {
                        DeletedCandidatesDetailView(
                            candidates: plan.manifest.deletedCandidates,
                            requiresConfirm: plan.manifest.requiresDeleteConfirm,
                            confirmReason: plan.manifest.deleteConfirmReason,
                            runner: runner,
                            loader: loader,
                            onSelectItem: { item in
                                lightbox = .deleted(item)
                            }
                        )
                    }
                }
            }
            .sheet(item: $lightbox) { target in
                let (_, loader) = ensureLoader()
                LightboxSheetView(target: target, loader: loader)
            }
        }
    }

    private var emptyStateView: some View {
        VStack(spacing: 14) {
            Image(systemName: "photo.stack")
                .font(.system(size: 52))
                .foregroundStyle(.blue)
            Text("尚未生成同步预览")
                .font(.headline)
            Text("扫描预览是 100% 只读操作，不会改动本机相册或 Immich 中的任何照片。扫描后可直观浏览每个云端相册、本机待上传与本机已删待留存项。")
                .font(.caption)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 28)
            Button {
                runner.triggerScanPreview()
            } label: {
                Label("立即扫描预览", systemImage: "arrow.clockwise")
            }
            .buttonStyle(.borderedProminent)
            .disabled(runner.isBusy || runner.settings.syncToken.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.systemGroupedBackground))
    }

    @ViewBuilder
    private func overviewContent(plan: SyncPlan, api: CoordinatorApi, loader: ThumbnailLoader) -> some View {
        let cloudAlbums = plan.manifest.pullSummary.albums
        let deletedCandidates = plan.manifest.deletedCandidates
        let allKeys = Set(cloudAlbums.map { SyncOptions.albumKey(for: $0.albumName) })
        let effectiveSelected = runner.options.selectedPullAlbumKeys ?? allKeys
        let selectedAlbumCount = cloudAlbums.filter { effectiveSelected.contains(SyncOptions.albumKey(for: $0.albumName)) }.count
        let selectedPullCount: Int64 = cloudAlbums.isEmpty
            ? plan.manifest.pullSummary.missingCount
            : cloudAlbums.filter { effectiveSelected.contains(SyncOptions.albumKey(for: $0.albumName)) }.reduce(0) { $0 + $1.missingCount }
        let selectedPullBytes: Int64 = cloudAlbums.isEmpty
            ? plan.manifest.pullSummary.missingTotalBytes
            : cloudAlbums.filter { effectiveSelected.contains(SyncOptions.albumKey(for: $0.albumName)) }.reduce(0) { $0 + $1.missingBytes }

        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    // Header & Phase Chips
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            VStack(alignment: .leading, spacing: 3) {
                                Text("本机 \(plan.localItems.count) 项 · 剩余空间 \(Formatters.formatBytes(plan.availableStorageBytes))")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                Text("点击任意卡片可浏览缩略图网格与大图")
                                    .font(.caption2)
                                    .foregroundStyle(.blue)
                            }
                            Spacer()
                            Button {
                                runner.triggerScanPreview()
                            } label: {
                                Image(systemName: "arrow.clockwise")
                            }
                            .disabled(runner.isBusy)
                        }

                        if plan.availableStorageBytes < selectedPullBytes && runner.options.enablePull {
                            Text("⚠️ 本机剩余空间不足以拉取已选 \(Formatters.formatBytes(selectedPullBytes))")
                                .font(.caption.weight(.medium))
                                .foregroundStyle(.red)
                        }

                        HStack(spacing: 8) {
                            PhaseTogglePill(
                                title: "上传 \(plan.uploadCandidates.count)",
                                icon: "icloud.and.arrow.up",
                                selected: runner.options.enableUpload
                            ) {
                                runner.options.enableUpload.toggle()
                            }
                            PhaseTogglePill(
                                title: "拉取 \(selectedPullCount)",
                                icon: "icloud.and.arrow.down",
                                selected: runner.options.enablePull
                            ) {
                                runner.options.enablePull.toggle()
                            }
                            if !deletedCandidates.isEmpty {
                                PhaseTogglePill(
                                    title: "留存 \(deletedCandidates.count)",
                                    icon: "archivebox",
                                    selected: runner.options.enableArchiveDeletes
                                ) {
                                    runner.options.enableArchiveDeletes.toggle()
                                }
                            }
                        }
                    }
                    .padding(14)
                    .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))

                    // Deleted Candidates Visual Card (parity with HarmonyOS & Android v0.7.1)
                    if !deletedCandidates.isEmpty {
                        DeletedOverviewCard(
                            candidates: deletedCandidates,
                            requiresConfirm: plan.manifest.requiresDeleteConfirm,
                            confirmReason: plan.manifest.deleteConfirmReason,
                            loader: loader,
                            enabled: runner.options.enableArchiveDeletes,
                            onToggleEnabled: { runner.options.enableArchiveDeletes.toggle() },
                            onOpenDetail: { path.append(PreviewRoute.deletedCandidates) }
                        )
                    }

                    // Local Upload Albums
                    if !plan.uploadAlbums.isEmpty {
                        Text("本机待上传相册（\(plan.uploadAlbums.count) 个 · \(plan.uploadCandidates.count) 项 · \(Formatters.formatBytes(plan.uploadCandidateBytes))）")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.blue)
                            .padding(.top, 2)

                        LazyVGrid(columns: [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)], spacing: 10) {
                            ForEach(plan.uploadAlbums) { album in
                                LocalAlbumCard(
                                    album: album,
                                    loader: loader,
                                    enabled: runner.options.enableUpload
                                )
                                .onTapGesture {
                                    path.append(PreviewRoute.localAlbum(album))
                                }
                            }
                        }
                    }

                    // Cloud Pull Albums
                    HStack(alignment: .center) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("云端相册（已选 \(selectedAlbumCount) / \(cloudAlbums.count) 个）")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(.blue)
                            Text("共 \(selectedPullCount) 项 · \(Formatters.formatBytes(selectedPullBytes)) · 自动创建并归入 iOS 相册")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        if !cloudAlbums.isEmpty {
                            HStack(spacing: 8) {
                                Button("全选") {
                                    runner.options.enablePull = true
                                    runner.options.selectedPullAlbumKeys = allKeys
                                }
                                .font(.caption.weight(.semibold))
                                Button("全不选") {
                                    runner.options.selectedPullAlbumKeys = []
                                }
                                .font(.caption.weight(.semibold))
                            }
                        }
                    }
                    .padding(.top, 4)

                    if cloudAlbums.isEmpty {
                        Text(
                            plan.manifest.pullSummary.missingCount == 0
                                ? "✅ 所有云端相册均已同步到本机，暂无待拉取项。"
                                : "待拉取 \(plan.manifest.pullSummary.missingCount) 项（约 \(Formatters.formatBytes(plan.manifest.pullSummary.missingTotalBytes))）。"
                        )
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(14)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 14))
                    } else {
                        LazyVGrid(columns: [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)], spacing: 10) {
                            ForEach(cloudAlbums) { album in
                                let key = SyncOptions.albumKey(for: album.albumName)
                                let isChecked = effectiveSelected.contains(key)
                                CloudAlbumCard(
                                    album: album,
                                    defaultAlbumName: runner.settings.defaultUnassignedAlbum,
                                    loader: loader,
                                    isChecked: isChecked,
                                    onToggleChecked: {
                                        var next = effectiveSelected
                                        if isChecked {
                                            next.remove(key)
                                        } else {
                                            next.insert(key)
                                            runner.options.enablePull = true
                                        }
                                        runner.options.selectedPullAlbumKeys = next
                                    }
                                )
                                .onTapGesture {
                                    path.append(PreviewRoute.cloudAlbum(album))
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 12)
            }
            .background(Color(.systemGroupedBackground))

            // Bottom Start Sync Bar
            VStack(spacing: 0) {
                Divider()
                let canStart = !runner.isBusy && (
                    runner.options.enableUpload ||
                        (runner.options.enablePull && (cloudAlbums.isEmpty || selectedAlbumCount > 0)) ||
                        runner.options.enableArchiveDeletes
                )
                Button(action: onStartSync) {
                    Label(
                        bottomBarTitle(
                            plan: plan,
                            selectedPullCount: selectedPullCount,
                            selectedPullBytes: selectedPullBytes
                        ),
                        systemImage: "play.fill"
                    )
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canStart)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
            }
            .background(.ultraThinMaterial)
        }
    }

    private func bottomBarTitle(plan: SyncPlan, selectedPullCount: Int64, selectedPullBytes: Int64) -> String {
        var parts: [String] = []
        if runner.options.enableUpload && !plan.uploadCandidates.isEmpty {
            parts.append("上传 \(plan.uploadCandidates.count)")
        }
        if runner.options.enablePull && selectedPullCount > 0 {
            parts.append("拉取 \(selectedPullCount) · \(Formatters.formatBytes(selectedPullBytes))")
        }
        if runner.options.enableArchiveDeletes && !plan.manifest.deletedCandidates.isEmpty {
            parts.append("留存 \(plan.manifest.deletedCandidates.count)")
        }
        return parts.isEmpty ? "按已勾选项开始同步" : "开始同步（\(parts.joined(separator: " / "))）"
    }
}

private struct PhaseTogglePill: View {
    let title: String
    let icon: String
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: selected ? "checkmark" : icon)
                    .font(.caption2)
                Text(title)
                    .font(.caption.weight(.medium))
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(selected ? Color.blue.opacity(0.16) : Color(.tertiarySystemFill), in: Capsule())
            .foregroundStyle(selected ? .blue : .secondary)
        }
        .buttonStyle(.plain)
    }
}

private struct DeletedOverviewCard: View {
    let candidates: [DeletedCandidateDto]
    let requiresConfirm: Bool
    let confirmReason: String?
    let loader: ThumbnailLoader
    let enabled: Bool
    let onToggleEnabled: () -> Void
    let onOpenDetail: () -> Void

    var body: some View {
        let previewStrip = Array(candidates.prefix(4))
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("本机已删 · 待留存（\(candidates.count) 项）")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.red)
                    Text(enabled ? "同步时仅归档至 Immich 留存相册（非物理删除），点击查看全部" : "已跳过本次留存归档，点击可查看列表")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button(action: onToggleEnabled) {
                    Image(systemName: enabled ? "checkmark.circle.fill" : "circle")
                        .font(.title3)
                        .foregroundStyle(enabled ? .red : .secondary)
                }
                .buttonStyle(.plain)
            }

            if requiresConfirm {
                Text("⚠️ 触发删除熔断：\(confirmReason ?? "超过安全阈值，执行同步时需二次确认")")
                    .font(.caption2)
                    .foregroundStyle(.red)
            }

            HStack(spacing: 6) {
                ForEach(Array(previewStrip.enumerated()), id: \.element.id) { idx, item in
                    let isOverflow = (idx == previewStrip.count - 1) && candidates.count > previewStrip.count
                    ZStack {
                        RemoteThumbnailView(loader: loader, assetId: item.immichAssetId)
                            .frame(maxWidth: .infinity)
                            .aspectRatio(1, contentMode: .fill)
                            .clipped()
                        if isOverflow {
                            Color.black.opacity(0.5)
                            Text("+\(candidates.count - previewStrip.count)")
                                .font(.headline.bold())
                                .foregroundStyle(.white)
                        }
                    }
                    .aspectRatio(1, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
                }
                if previewStrip.count < 4 {
                    ForEach(0..<(4 - previewStrip.count), id: \.self) { _ in
                        Color.clear
                            .aspectRatio(1, contentMode: .fit)
                    }
                }
            }
        }
        .padding(12)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .stroke(Color.red.opacity(0.25), lineWidth: 1)
        )
        .contentShape(Rectangle())
        .onTapGesture(perform: onOpenDetail)
    }
}

private struct CloudAlbumCard: View {
    let album: PullAlbumSummaryDto
    let defaultAlbumName: String
    let loader: ThumbnailLoader
    let isChecked: Bool
    let onToggleChecked: () -> Void

    var body: some View {
        let title = (album.albumName?.isEmpty == false ? album.albumName! : "未归类 → \(defaultAlbumName)")
        let targetHint = GalleryRepository.resolveTargetAlbumTitle(
            cloudAlbum: album.albumName,
            defaultAlbumName: defaultAlbumName
        ).map { "iOS 相册：\($0)" } ?? "iOS 图库（最近项目）"

        VStack(alignment: .leading, spacing: 0) {
            ZStack {
                RemoteThumbnailView(loader: loader, assetId: album.coverAssetId)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()

                VStack {
                    HStack {
                        Spacer()
                        Button(action: onToggleChecked) {
                            Image(systemName: isChecked ? "checkmark.circle.fill" : "circle")
                                .font(.title3)
                                .foregroundStyle(isChecked ? .blue : .white)
                                .padding(4)
                                .background(Color.black.opacity(0.45), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .padding(6)
                    }
                    Spacer()
                    HStack {
                        Text("\(album.missingCount) 项 · \(Formatters.formatBytes(album.missingBytes))")
                            .font(.caption2.weight(.medium))
                            .foregroundStyle(.white)
                            .lineLimit(1)
                        Spacer()
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                    .background(
                        LinearGradient(
                            colors: [.clear, .black.opacity(0.65)],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                }
            }
            .aspectRatio(1.12, contentMode: .fit)
            .clipped()

            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(1)
                Text(targetHint)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
        }
        .background(Color(.secondarySystemGroupedBackground))
        .clipShape(RoundedRectangle(cornerRadius: 14))
    }
}

private struct LocalAlbumCard: View {
    let album: LocalAlbumSummary
    let loader: ThumbnailLoader
    let enabled: Bool

    var body: some View {
        let title = (album.albumName?.isEmpty == false ? album.albumName! : "未分类")
        VStack(alignment: .leading, spacing: 0) {
            ZStack {
                LocalThumbnailView(loader: loader, localIdentifier: album.coverLocalId)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()

                VStack {
                    HStack {
                        Text(enabled ? "待上传" : "已跳过")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(enabled ? Color.blue.opacity(0.85) : Color.black.opacity(0.55), in: RoundedRectangle(cornerRadius: 6))
                            .padding(6)
                        Spacer()
                    }
                    Spacer()
                    HStack {
                        Text("\(album.count) 项 · \(Formatters.formatBytes(album.totalBytes))")
                            .font(.caption2.weight(.medium))
                            .foregroundStyle(.white)
                        Spacer()
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                    .background(
                        LinearGradient(
                            colors: [.clear, .black.opacity(0.65)],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                }
            }
            .aspectRatio(1.2, contentMode: .fit)
            .clipped()

            Text(title)
                .font(.subheadline.weight(.semibold))
                .lineLimit(1)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        }
        .background(Color(.secondarySystemGroupedBackground))
        .clipShape(RoundedRectangle(cornerRadius: 14))
    }
}

// MARK: - Detail Grid Screens

private struct CloudAlbumDetailView: View {
    let album: PullAlbumSummaryDto
    @ObservedObject var runner: SyncRunner
    let api: CoordinatorApi
    let loader: ThumbnailLoader
    let onSelectItem: (PullAssetItemDto, String) -> Void

    @State private var items: [PullAssetItemDto] = []
    @State private var isLoading = false
    @State private var hasMore = true
    @State private var cursorTakenAt: Int64? = nil
    @State private var cursorAssetId: String? = nil
    @State private var loadError: String? = nil

    private var albumTitle: String {
        album.albumName?.isEmpty == false ? album.albumName! : "未归类 → \(runner.settings.defaultUnassignedAlbum)"
    }

    private var targetLabel: String {
        GalleryRepository.resolveTargetAlbumTitle(
            cloudAlbum: album.albumName,
            defaultAlbumName: runner.settings.defaultUnassignedAlbum
        ).map { "iOS 相册：\($0)" } ?? "iOS 图库（最近项目）"
    }

    var body: some View {
        let allKeys = Set((runner.syncPlan?.manifest.pullSummary.albums ?? []).map { SyncOptions.albumKey(for: $0.albumName) })
        let effectiveSelected = runner.options.selectedPullAlbumKeys ?? allKeys
        let key = SyncOptions.albumKey(for: album.albumName)
        let isChecked = effectiveSelected.contains(key)

        Group {
            if let loadError, items.isEmpty {
                VStack(spacing: 10) {
                    Text("加载失败：\(loadError)")
                        .font(.caption)
                        .foregroundStyle(.red)
                    Button("重试") {
                        hasMore = true
                        Task { await loadNextPage() }
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding()
            } else {
                ScrollView {
                    LazyVGrid(
                        columns: [
                            GridItem(.flexible(), spacing: 3),
                            GridItem(.flexible(), spacing: 3),
                            GridItem(.flexible(), spacing: 3),
                        ],
                        spacing: 3
                    ) {
                        ForEach(items) { item in
                            ZStack(alignment: .bottomTrailing) {
                                RemoteThumbnailView(loader: loader, assetId: item.immichAssetId)
                                    .frame(maxWidth: .infinity)
                                    .aspectRatio(1, contentMode: .fill)
                                    .clipped()
                                if item.mediaType.caseInsensitiveCompare("VIDEO") == .orderedSame {
                                    Image(systemName: "play.circle.fill")
                                        .font(.body)
                                        .foregroundStyle(.white.opacity(0.9))
                                        .padding(4)
                                }
                            }
                            .aspectRatio(1, contentMode: .fit)
                            .clipShape(RoundedRectangle(cornerRadius: 4))
                            .onTapGesture {
                                onSelectItem(item, targetLabel)
                            }
                            .onAppear {
                                if item.id == items.last?.id && hasMore && !isLoading {
                                    Task { await loadNextPage() }
                                }
                            }
                        }
                    }
                    .padding(3)

                    if isLoading {
                        ProgressView().padding(.vertical, 16)
                    } else if !hasMore && !items.isEmpty {
                        Text("已加载全部 \(items.count) 项")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .padding(.vertical, 12)
                    }
                }
            }
        }
        .navigationTitle(albumTitle)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    var next = effectiveSelected
                    if isChecked {
                        next.remove(key)
                    } else {
                        next.insert(key)
                        runner.options.enablePull = true
                    }
                    runner.options.selectedPullAlbumKeys = next
                } label: {
                    Label(isChecked ? "已勾选" : "未勾选", systemImage: isChecked ? "checkmark.circle.fill" : "circle")
                }
            }
        }
        .task(id: album.id) {
            if items.isEmpty {
                await loadNextPage()
            }
        }
    }

    private func loadNextPage() async {
        guard !isLoading && hasMore else { return }
        isLoading = true
        loadError = nil
        do {
            let batch = try await api.pullBatch(
                deviceId: runner.settings.deviceId,
                limit: 90,
                cursorTakenAt: cursorTakenAt,
                cursorAssetId: cursorAssetId,
                selectedAlbums: [album.albumName],
                order: "DESC"
            )
            items.append(contentsOf: batch.items)
            cursorTakenAt = batch.nextCursorTakenAt
            cursorAssetId = batch.nextCursorAssetId
            hasMore = batch.hasMore && !batch.items.isEmpty
        } catch {
            loadError = error.localizedDescription
            hasMore = false
        }
        isLoading = false
    }
}

private struct LocalAlbumDetailView: View {
    let album: LocalAlbumSummary
    let loader: ThumbnailLoader
    let onSelectItem: (LocalMediaItem) -> Void

    var body: some View {
        ScrollView {
            LazyVGrid(
                columns: [
                    GridItem(.flexible(), spacing: 3),
                    GridItem(.flexible(), spacing: 3),
                    GridItem(.flexible(), spacing: 3),
                ],
                spacing: 3
            ) {
                ForEach(album.items) { item in
                    ZStack(alignment: .bottomTrailing) {
                        LocalThumbnailView(loader: loader, localIdentifier: item.localId)
                            .frame(maxWidth: .infinity)
                            .aspectRatio(1, contentMode: .fill)
                            .clipped()
                        if item.mediaType.caseInsensitiveCompare("VIDEO") == .orderedSame {
                            Image(systemName: "play.circle.fill")
                                .font(.body)
                                .foregroundStyle(.white.opacity(0.9))
                                .padding(4)
                        }
                    }
                    .aspectRatio(1, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: 4))
                    .onTapGesture { onSelectItem(item) }
                }
            }
            .padding(3)
        }
        .navigationTitle("本机 · \(album.albumName ?? "未分类")")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct DeletedCandidatesDetailView: View {
    let candidates: [DeletedCandidateDto]
    let requiresConfirm: Bool
    let confirmReason: String?
    @ObservedObject var runner: SyncRunner
    let loader: ThumbnailLoader
    let onSelectItem: (DeletedCandidateDto) -> Void

    var body: some View {
        VStack(spacing: 0) {
            if requiresConfirm {
                Text("⚠️ 触发删除熔断：\(confirmReason ?? "超过安全阈值，执行同步时需二次确认")")
                    .font(.caption)
                    .foregroundStyle(.red)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(Color.red.opacity(0.08))
            }

            ScrollView {
                LazyVGrid(
                    columns: [
                        GridItem(.flexible(), spacing: 3),
                        GridItem(.flexible(), spacing: 3),
                        GridItem(.flexible(), spacing: 3),
                    ],
                    spacing: 3
                ) {
                    ForEach(candidates) { item in
                        ZStack(alignment: .topLeading) {
                            RemoteThumbnailView(loader: loader, assetId: item.immichAssetId)
                                .frame(maxWidth: .infinity)
                                .aspectRatio(1, contentMode: .fill)
                                .clipped()
                            Text("待留存")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 4)
                                .padding(.vertical, 2)
                                .background(Color.red.opacity(0.85), in: RoundedRectangle(cornerRadius: 4))
                                .padding(4)
                        }
                        .aspectRatio(1, contentMode: .fit)
                        .clipShape(RoundedRectangle(cornerRadius: 4))
                        .onTapGesture { onSelectItem(item) }
                    }
                }
                .padding(3)
            }
        }
        .navigationTitle("本机已删 · 待留存（\(candidates.count)）")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    runner.options.enableArchiveDeletes.toggle()
                } label: {
                    Label(
                        runner.options.enableArchiveDeletes ? "留存开启" : "已跳过",
                        systemImage: runner.options.enableArchiveDeletes ? "checkmark.circle.fill" : "circle"
                    )
                }
            }
        }
    }
}

private struct LightboxSheetView: View {
    let target: LightboxItem
    let loader: ThumbnailLoader
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                ZStack {
                    Color.black
                    switch target {
                    case .remote(let item, _):
                        RemoteThumbnailView(loader: loader, assetId: item.immichAssetId, size: "preview", contentMode: .fit)
                    case .local(let item):
                        LocalThumbnailView(loader: loader, localIdentifier: item.localId, targetPx: 1200, contentMode: .fit)
                    case .deleted(let item):
                        RemoteThumbnailView(loader: loader, assetId: item.immichAssetId, size: "preview", contentMode: .fit)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)

                VStack(alignment: .leading, spacing: 5) {
                    switch target {
                    case .remote(let item, let targetAlbum):
                        Text(item.originalFilename)
                            .font(.subheadline.weight(.semibold))
                        Text("\(targetAlbum)  ·  \(Formatters.formatBytes(item.fileSize))")
                            .font(.caption)
                            .foregroundStyle(.blue)
                        Text("拍摄时间：\(Formatters.formatDateTime(item.canonicalTakenAt))  ·  \(item.mediaType)  ·  EXIF: \(item.exifStatus)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    case .local(let item):
                        Text(item.displayName)
                            .font(.subheadline.weight(.semibold))
                        Text("本机相册：\(item.albumName ?? "未分类")  ·  \(Formatters.formatBytes(item.fileSize))")
                            .font(.caption)
                            .foregroundStyle(.blue)
                        Text("拍摄时间：\(Formatters.formatDateTime(item.takenAtSeconds))  ·  \(item.mediaType)")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    case .deleted(let item):
                        Text(item.originalFilename)
                            .font(.subheadline.weight(.semibold))
                        Text("状态：本机已删除，同步后将移入 Immich 留存相册（不会物理删除）")
                            .font(.caption)
                            .foregroundStyle(.red)
                        Text("拍摄时间：\(Formatters.formatDateTime(item.canonicalTakenAt))  ·  ID: \(item.immichAssetId.prefix(12))...")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
                .background(Color(.secondarySystemBackground))
            }
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("关闭") { dismiss() }
                }
            }
        }
    }
}
