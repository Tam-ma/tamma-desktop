import AppKit
import SwiftUI
import WidgetKit

@MainActor
final class MenuBarUsageModel: ObservableObject {
    @Published var snapshot: WidgetSnapshotV1?
    @Published var isRefreshing = false
    @Published var now = Date()

    private var timer: Timer?

    init() {
        self.snapshot = UsageWidgetStore.loadSnapshot()
        startTimer()
    }

    var menuBarLabel: String {
        guard let pct = snapshot?.pooledRemainingPercent else { return "—" }
        return "\(pct)%"
    }

    func startTimer() {
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 60, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.reloadLocal()
            }
        }
    }

    func reloadLocal() {
        now = Date()
        if let snap = UsageWidgetStore.loadSnapshot(now: now) {
            snapshot = snap
            UsageWidgetStore.saveAppGroupMirror(snap)
            WidgetCenter.shared.reloadAllTimelines()
        }
    }

    func refreshNow() {
        isRefreshing = true
        Task.detached(priority: .userInitiated) {
            let fresh = UsageWidgetStore.refreshViaCLI()
            await MainActor.run {
                self.now = Date()
                if let fresh {
                    self.snapshot = fresh
                }
                self.isRefreshing = false
                WidgetCenter.shared.reloadAllTimelines()
            }
        }
    }

    func openTammaUsage() {
        if let url = URL(string: "tamma://usage") {
            NSWorkspace.shared.open(url)
        }
    }
}

@main
struct TammaUsageMenuBarApp: App {
    @StateObject private var model = MenuBarUsageModel()

    var body: some Scene {
        MenuBarExtra {
            MenuBarPopoverView(model: model)
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "gauge.with.dots.needle.67percent")
                Text(model.menuBarLabel).monospacedDigit()
            }
        }
        .menuBarExtraStyle(.window)
    }
}

struct MenuBarPopoverView: View {
    @ObservedObject var model: MenuBarUsageModel
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let snap = model.snapshot
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Text("Usage & Limits")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                Spacer()
                if let snap, snap.freshness != .live {
                    freshnessBadge(snap)
                }
                Button {
                    model.refreshNow()
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                }
                .buttonStyle(.plain)
                .disabled(model.isRefreshing)
            }

            if let snap, !snap.accounts.isEmpty {
                VStack(spacing: 0) {
                    ForEach(Array(snap.accounts.prefix(5).enumerated()), id: \.element.id) { idx, acc in
                        if idx > 0 {
                            Divider().overlay(QuietStudioWidgetTheme.rowRule(scheme))
                        }
                        popoverRow(acc)
                    }
                }
                Divider().overlay(QuietStudioWidgetTheme.rowRule(scheme))
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 5) {
                            Text(UsageWidgetFormatting.currency(snap.spend.todayUsd))
                                .font(.system(size: 12, weight: .medium, design: .monospaced))
                                .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                            Text("/")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                            Text(UsageWidgetFormatting.currency(snap.spend.weekUsd))
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                        }
                        Text("API-equivalent usage, not plan pricing.")
                            .font(.system(size: 9.5))
                            .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                    }
                    Spacer()
                    Button("Open Usage ↗") {
                        model.openTammaUsage()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                }
            } else {
                Text("Start Tamma Desktop to view live provider limits and API-equivalent spend.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                    .padding(.vertical, 8)
            }
        }
        .padding(16)
        .frame(width: 328)
        .background(QuietStudioGridBackground(kind: .popover))
    }

    private func freshnessBadge(_ snap: WidgetSnapshotV1) -> some View {
        let isOffline = snap.freshness == .offline
        let color = isOffline
            ? QuietStudioWidgetTheme.statusColor(.exhausted, scheme)
            : QuietStudioWidgetTheme.statusColor(.low, scheme)
        let label = isOffline
            ? "OFFLINE"
            : "STALE · \(UsageWidgetFormatting.staleMinutes(snap.generatedAtMs, now: model.now))M"
        return HStack(spacing: 4) {
            Circle().fill(color).frame(width: 5, height: 5)
            Text(label).font(.system(size: 9, weight: .medium, design: .monospaced))
        }
        .foregroundStyle(color)
        .padding(.horizontal, 7)
        .padding(.vertical, 3)
        .background(color.opacity(0.12))
        .clipShape(Capsule())
    }

    private func popoverRow(_ acc: WidgetAccount) -> some View {
        let reset = UsageWidgetFormatting.resetCountdown(acc.resetsAtMs, now: model.now)
        let color = QuietStudioWidgetTheme.statusColor(acc.state, scheme)
        return VStack(spacing: 5) {
            HStack {
                HStack(spacing: 6) {
                    Circle().fill(color).frame(width: 6, height: 6)
                    Text(acc.label)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                        .lineLimit(1)
                }
                Spacer()
                HStack(spacing: 8) {
                    if acc.state == .exhausted {
                        Text("Exhausted")
                            .foregroundStyle(QuietStudioWidgetTheme.statusColor(.exhausted, scheme))
                    } else if acc.state == .unknown {
                        Text("Unknown")
                            .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                    } else if !reset.isEmpty {
                        Text(reset)
                            .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                    }
                    Text(acc.remainingPercent.map { "\($0)%" } ?? "—")
                        .fontWeight(.medium)
                        .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                }
                .font(.system(size: 10.5, design: .monospaced))
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(QuietStudioWidgetTheme.track(scheme))
                    if acc.state != .unknown {
                        Capsule()
                            .fill(QuietStudioWidgetTheme.ringStroke(acc.state, scheme))
                            .frame(width: geo.size.width * Double(acc.remainingPercent ?? 0) / 100.0)
                    }
                }
            }
            .frame(height: 4)
        }
        .padding(.vertical, 7)
    }
}
