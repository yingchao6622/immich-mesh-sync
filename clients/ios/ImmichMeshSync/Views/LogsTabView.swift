import SwiftUI
import UIKit

struct LogsTabView: View {
    @ObservedObject var runner: SyncRunner
    @State private var copiedToast = false

    var body: some View {
        NavigationStack {
            Group {
                if runner.logs.isEmpty {
                    VStack(spacing: 10) {
                        Image(systemName: "terminal")
                            .font(.largeTitle)
                            .foregroundStyle(.secondary)
                        Text("暂无运行日志")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    ScrollViewReader { proxy in
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: 6) {
                                ForEach(Array(runner.logs.enumerated()), id: \.offset) { idx, line in
                                    Text(line)
                                        .font(.system(.caption, design: .monospaced))
                                        .foregroundStyle(colorForLine(line))
                                        .textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .id(idx)
                                }
                            }
                            .padding(12)
                        }
                        .onChange(of: runner.logs.count) { count in
                            if count > 0 {
                                withAnimation(.easeOut(duration: 0.15)) {
                                    proxy.scrollTo(count - 1, anchor: .bottom)
                                }
                            }
                        }
                    }
                }
            }
            .background(Color(.systemGroupedBackground))
            .navigationTitle("运行日志（\(runner.logs.count)）")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button {
                        UIPasteboard.general.string = runner.logs.joined(separator: "\n")
                        copiedToast = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                            copiedToast = false
                        }
                    } label: {
                        Image(systemName: copiedToast ? "checkmark" : "doc.on.doc")
                    }
                    .disabled(runner.logs.isEmpty)

                    Button(role: .destructive) {
                        runner.clearLogs()
                    } label: {
                        Image(systemName: "trash")
                    }
                    .disabled(runner.logs.isEmpty)
                }
            }
        }
    }

    private func colorForLine(_ line: String) -> Color {
        if line.contains("❌") { return .red }
        if line.contains("⚠️") { return .orange }
        if line.contains("✅") || line.contains("🎉") { return .green }
        return .primary
    }
}
