import AppIntents
import SwiftUI
import WidgetKit

struct RefreshTammaUsageIntent: AppIntent {
    static let title: LocalizedStringResource = "Refresh Tamma Usage & Limits"
    static let description = IntentDescription("Refreshes remaining AI provider quota and spend from Tamma Desktop.")

    func perform() async throws -> some IntentResult {
        _ = UsageWidgetStore.refreshViaCLI()
        WidgetCenter.shared.reloadAllTimelines()
        return .result()
    }
}

struct TammaUsageEntry: TimelineEntry {
    let date: Date
    let snapshot: WidgetSnapshotV1?
}

struct TammaUsageProvider: TimelineProvider {
    func placeholder(in context: Context) -> TammaUsageEntry {
        TammaUsageEntry(date: Date(), snapshot: UsageWidgetFormatting.sample())
    }

    func getSnapshot(in context: Context, completion: @escaping @Sendable (TammaUsageEntry) -> Void) {
        let now = Date()
        let snap = UsageWidgetStore.loadSnapshot(now: now) ?? (context.isPreview ? UsageWidgetFormatting.sample(now: now) : nil)
        completion(TammaUsageEntry(date: now, snapshot: snap))
    }

    func getTimeline(in context: Context, completion: @escaping @Sendable (Timeline<TammaUsageEntry>) -> Void) {
        let now = Date()
        let snap = UsageWidgetStore.loadSnapshot(now: now)
        let next = Calendar.current.date(byAdding: .minute, value: 15, to: now) ?? now.addingTimeInterval(900)
        completion(Timeline(entries: [TammaUsageEntry(date: now, snapshot: snap)], policy: .after(next)))
    }
}

struct TammaUsageWidgetView: View {
    @Environment(\.widgetFamily) private var family
    @Environment(\.colorScheme) private var scheme
    let entry: TammaUsageEntry

    private var surfaceKind: WidgetSurfaceKind {
        switch family {
        case .systemSmall: .small
        case .systemLarge: .large
        default: .medium
        }
    }

    var body: some View {
        Group {
            if let snap = entry.snapshot, !snap.accounts.isEmpty {
                switch family {
                case .systemSmall: smallView(snap)
                case .systemLarge: largeView(snap)
                default: mediumView(snap)
                }
            } else {
                emptyView
            }
        }
        .containerBackground(for: .widget) {
            QuietStudioGridBackground(kind: surfaceKind)
        }
    }

    private func headerBar(title: String, large: Bool = false) -> some View {
        HStack(spacing: 6) {
            Text(title)
                .font(.system(size: large ? 15 : 12.5, weight: .medium))
                .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
            Spacer()
            Button(intent: RefreshTammaUsageIntent()) {
                Image(systemName: "arrow.clockwise")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
            }
            .buttonStyle(.plain)
        }
    }

    private func smallView(_ snap: WidgetSnapshotV1) -> some View {
        let top = Array(snap.accounts.prefix(3))
        return VStack(alignment: .leading, spacing: 6) {
            headerBar(title: "Usage & Limits")
            VStack(spacing: 0) {
                ForEach(Array(top.enumerated()), id: \.element.id) { idx, acc in
                    if idx > 0 {
                        Divider().overlay(QuietStudioWidgetTheme.rowRule(scheme))
                    }
                    HStack(spacing: 6) {
                        Circle()
                            .fill(QuietStudioWidgetTheme.statusColor(acc.state, scheme))
                            .frame(width: 6, height: 6)
                        Text(acc.label)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                            .lineLimit(1)
                        Spacer()
                        Text(acc.remainingPercent.map { "\($0)%" } ?? "—")
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                    }
                    .padding(.vertical, 6)
                }
            }
            Spacer(minLength: 0)
            Divider().overlay(QuietStudioWidgetTheme.rowRule(scheme))
            HStack(alignment: .firstTextBaseline) {
                Text("TODAY")
                    .font(.system(size: 8.5, weight: .medium))
                    .tracking(0.6)
                    .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                Spacer()
                Text(UsageWidgetFormatting.currency(snap.spend.todayUsd))
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
            }
            .padding(.top, 4)
        }
    }

    private func mediumView(_ snap: WidgetSnapshotV1) -> some View {
        let topFour = Array(snap.accounts.prefix(4))
        return VStack(alignment: .leading, spacing: 10) {
            headerBar(title: "Usage & Limits")
            HStack(spacing: 8) {
                ForEach(topFour) { acc in
                    UsageAccountTileView(account: acc, now: entry.date, compact: true)
                }
            }
            spendPanel(snap.spend, showNote: false)
        }
    }

    private func largeView(_ snap: WidgetSnapshotV1) -> some View {
        let topFour = Array(snap.accounts.prefix(4))
        let rest = Array(snap.accounts.dropFirst(4).prefix(4))
        return VStack(alignment: .leading, spacing: 10) {
            headerBar(title: "Usage & Limits", large: true)
            HStack(spacing: 8) {
                ForEach(topFour) { acc in
                    UsageAccountTileView(account: acc, now: entry.date, compact: false)
                }
            }
            if !rest.isEmpty {
                Text("REMAINING ACCOUNTS")
                    .font(.system(size: 9.5, weight: .medium))
                    .tracking(0.8)
                    .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                    .padding(.top, 2)
                VStack(spacing: 0) {
                    ForEach(Array(rest.enumerated()), id: \.element.id) { idx, acc in
                        if idx > 0 {
                            Divider().overlay(QuietStudioWidgetTheme.rowRule(scheme))
                        }
                        remainingRow(acc)
                    }
                }
            }
            Spacer(minLength: 0)
            spendPanel(snap.spend, showNote: true)
        }
    }

    private func remainingRow(_ acc: WidgetAccount) -> some View {
        let reset = UsageWidgetFormatting.resetCountdown(acc.resetsAtMs, now: entry.date)
        let color = QuietStudioWidgetTheme.statusColor(acc.state, scheme)
        return HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(acc.label)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                    .lineLimit(1)
                Text(acc.remainingPercent.map { "\($0)% remaining" } ?? "Unknown")
                    .font(.system(size: 9.5, design: .monospaced))
                    .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
            }
            Spacer()
            if !reset.isEmpty && acc.state != .exhausted {
                Text(reset)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
            }
            HStack(spacing: 4) {
                Circle().fill(color).frame(width: 5, height: 5)
                Text(pillLabel(acc.state))
                    .font(.system(size: 9, weight: .medium, design: .monospaced))
            }
            .foregroundStyle(color)
            .padding(.horizontal, 7)
            .padding(.vertical, 3)
            .background(color.opacity(0.12))
            .clipShape(Capsule())
        }
        .padding(.vertical, 6)
    }

    private func pillLabel(_ state: WidgetAccountState) -> String {
        switch state {
        case .active: "ACTIVE"
        case .low: "LOW"
        case .exhausted: "EXHAUSTED"
        case .unknown: "UNKNOWN"
        }
    }

    private func spendPanel(_ spend: WidgetSpend, showNote: Bool) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("TODAY")
                        .font(.system(size: 8.5, weight: .medium))
                        .tracking(0.6)
                        .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(UsageWidgetFormatting.currency(spend.todayUsd))
                            .font(.system(size: 13, weight: .medium, design: .monospaced))
                            .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                        if spend.todayTokens > 0 {
                            Text("\(UsageWidgetFormatting.tokens(spend.todayTokens)) tok")
                                .font(.system(size: 9.5, design: .monospaced))
                                .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                        }
                    }
                }
                Divider().frame(height: 22).overlay(QuietStudioWidgetTheme.border(scheme))
                VStack(alignment: .leading, spacing: 1) {
                    Text("7-DAY")
                        .font(.system(size: 8.5, weight: .medium))
                        .tracking(0.6)
                        .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(UsageWidgetFormatting.currency(spend.weekUsd))
                            .font(.system(size: 13, weight: .medium, design: .monospaced))
                            .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                        if spend.weekTokens > 0 {
                            Text("\(UsageWidgetFormatting.tokens(spend.weekTokens)) tok")
                                .font(.system(size: 9.5, design: .monospaced))
                                .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
                        }
                    }
                }
                Spacer(minLength: 0)
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(QuietStudioWidgetTheme.track(scheme))
                    Capsule()
                        .fill(QuietStudioWidgetTheme.textPrimary(scheme))
                        .frame(width: max(4, geo.size.width * min(1, max(0, spend.todayShareOfWeek))))
                }
            }
            .frame(height: 5)
            if showNote {
                Text("API-equivalent usage, not plan pricing.")
                    .font(.system(size: 9.5))
                    .foregroundStyle(QuietStudioWidgetTheme.textMuted(scheme))
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(QuietStudioWidgetTheme.tileBackground(scheme))
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(QuietStudioWidgetTheme.border(scheme), lineWidth: 1))
        .clipShape(RoundedRectangle(cornerRadius: 12))
    }

    private var emptyView: some View {
        VStack(alignment: .leading, spacing: 8) {
            headerBar(title: "Usage & Limits")
            Spacer()
            Text("Start Tamma Desktop to populate your provider quotas and spend.")
                .font(.system(size: 11))
                .foregroundStyle(QuietStudioWidgetTheme.textSecondary(scheme))
            Spacer()
        }
    }
}

@main
struct TammaUsageWidgetBundle: WidgetBundle {
    var body: some Widget {
        TammaUsageWidget()
    }
}

struct TammaUsageWidget: Widget {
    let kind = "TammaUsageWidget"

    var body: some WidgetConfiguration {
        StaticConfiguration(kind: kind, provider: TammaUsageProvider()) { entry in
            TammaUsageWidgetView(entry: entry)
        }
        .configurationDisplayName("Tamma Usage & Limits")
        .description("Live AI provider quota headroom, reset timers, and API-equivalent spend from Tamma Desktop.")
        .supportedFamilies([.systemSmall, .systemMedium, .systemLarge])
    }
}
