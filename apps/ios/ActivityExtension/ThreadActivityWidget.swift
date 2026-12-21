import ActivityKit
import SwiftUI
import WidgetKit
import TammaCore

@main
struct TammaWidgetsBundle: WidgetBundle {
    var body: some Widget {
        ThreadActivityWidget()
        TammaUsageWidget()
    }
}

struct ThreadActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: ThreadActivity.self) { context in
            ThreadSummary(state: context.state).padding()
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.center) { ThreadSummary(state: context.state) }
            } compactLeading: { Image(systemName: "bubble.left.and.bubble.right") }
              compactTrailing: { Text(context.state.active, format: .number) }
              minimal: { Text(context.state.attention > 0 ? "!" : String(context.state.active)) }
        }
    }
}

struct ThreadSummary: View {
    let state: ThreadActivity.ContentState
    @Environment(\.colorScheme) private var appearance
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(state.arabic ? "\(state.active) نشط · \(state.attention) بحاجة إلى انتباه" :
                    "\(state.active) active · \(state.attention) need attention").font(.headline)
            ForEach(Array(state.rows.enumerated()), id: \.offset) { _, row in
                let status = label(row.status)
                let c = QuietStudio.color(status.1, appearance == .dark ? .dark : .light)
                HStack {
                    Text(row.title).lineLimit(1); Spacer()
                    Text(status.0).foregroundStyle(Color(red: Double(c.red)/255, green: Double(c.green)/255, blue: Double(c.blue)/255))
                }.font(.caption)
            }
        }.environment(\.layoutDirection, state.arabic ? .rightToLeft : .leftToRight)
    }
    private func label(_ value: String) -> (String, TokenRole) {
        switch value {
        case "working": (state.arabic ? "قيد التنفيذ" : "In progress", .working)
        case "waiting_for_approval": (state.arabic ? "مراجعة" : "Review", .approval)
        case "failed": (state.arabic ? "بحاجة إلى انتباه" : "Needs attention", .approval)
        default: (state.arabic ? "بانتظار" : "Waiting", .input)
        }
    }
}

// MARK: - Tamma Usage & Limits Widget (Home Screen & Lock Screen)

struct UsageWidgetEntry: TimelineEntry {
    let date: Date
    let snapshot: UsageWidgetSnapshotV1?
}

struct UsageWidgetTimelineProvider: TimelineProvider {
    func placeholder(in context: Context) -> UsageWidgetEntry {
        UsageWidgetEntry(date: Date(), snapshot: UsageWidgetFormatting.sample())
    }

    func getSnapshot(in context: Context, completion: @escaping @Sendable (UsageWidgetEntry) -> Void) {
        let now = Date()
        let snap = UsageWidgetAppGroupStore.load(now: now) ?? (context.isPreview ? UsageWidgetFormatting.sample(now: now) : nil)
        completion(UsageWidgetEntry(date: now, snapshot: snap))
    }

    func getTimeline(in context: Context, completion: @escaping @Sendable (Timeline<UsageWidgetEntry>) -> Void) {
        let now = Date()
        let snap = UsageWidgetAppGroupStore.load(now: now)
        let next = Calendar.current.date(byAdding: .minute, value: 15, to: now) ?? now.addingTimeInterval(900)
        completion(Timeline(entries: [UsageWidgetEntry(date: now, snapshot: snap)], policy: .after(next)))
    }
}

struct TammaUsageWidget: Widget {
    let kind = "TammaUsageWidget"

    var body: some WidgetConfiguration {
        StaticConfiguration(kind: kind, provider: UsageWidgetTimelineProvider()) { entry in
            TammaUsageWidgetEntryView(entry: entry)
        }
        .configurationDisplayName("Usage & Limits")
        .description("Content-free AI provider quota headroom, reset timers, and API-equivalent spend.")
        .supportedFamilies([
            .systemSmall,
            .systemMedium,
            .systemLarge,
            .accessoryCircular,
            .accessoryRectangular,
        ])
    }
}

private struct TammaUsageWidgetEntryView: View {
    @Environment(\.widgetFamily) private var family
    @Environment(\.colorScheme) private var appearance
    @Environment(\.locale) private var locale
    let entry: UsageWidgetEntry

    private var arabic: Bool { locale.language.languageCode?.identifier == "ar" }
    private var dark: Bool { appearance == .dark }

    private func rgba(_ role: TokenRole) -> Color {
        let c = QuietStudio.color(role, dark ? .dark : .light)
        return Color(red: Double(c.red) / 255, green: Double(c.green) / 255, blue: Double(c.blue) / 255, opacity: c.alpha)
    }

    private func stateColor(_ state: UsageWidgetAccountState) -> Color {
        switch state {
        case .active: rgba(.success)
        case .low: rgba(.warning)
        case .exhausted: rgba(.danger)
        case .unknown: rgba(.textSecondary)
        }
    }

    var body: some View {
        Group {
            switch family {
            case .accessoryCircular:
                accessoryCircularView
            case .accessoryRectangular:
                accessoryRectangularView
            default:
                homeScreenBody
            }
        }
        .widgetURL(URL(string: "tamma://quotas"))
        .environment(\.layoutDirection, arabic ? .rightToLeft : .leftToRight)
        .containerBackground(for: .widget) {
            if family == .accessoryCircular || family == .accessoryRectangular {
                Color.clear
            } else {
                dark ? Color(red: 0x1B / 255.0, green: 0x1B / 255.0, blue: 0x1F / 255.0) : Color.white
            }
        }
    }

    // 05 · Lock Screen Accessory Circular (content-free pooled headroom)
    private var accessoryCircularView: some View {
        let pct = entry.snapshot?.pooledRemainingPercent
        let frac = Double(pct ?? 0) / 100.0
        return ZStack {
            Circle().stroke(Color.primary.opacity(0.22), lineWidth: 4.5)
            if pct == nil {
                Circle().stroke(Color.primary.opacity(0.5), style: StrokeStyle(lineWidth: 4.5, dash: [3, 3]))
            } else if frac > 0 {
                Circle()
                    .trim(from: 0, to: frac)
                    .stroke(Color.primary, style: StrokeStyle(lineWidth: 4.5, lineCap: .round))
                    .rotationEffect(.degrees(-90))
            }
            Text(pct.map { "\($0)%" } ?? "—")
                .font(.system(size: 13, weight: .semibold, design: .monospaced))
        }
    }

    // 05 · Lock Screen Accessory Rectangular (content-free headroom + next reset)
    private var accessoryRectangularView: some View {
        let pct = entry.snapshot?.pooledRemainingPercent
        let reset = UsageWidgetFormatting.resetCountdown(entry.snapshot?.nextResetAtMs, now: entry.date, arabic: arabic)
        return VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(arabic ? "السعة المتبقية" : "Quota Headroom")
                    .font(.system(size: 11, weight: .semibold))
                Spacer()
                Text(pct.map { "\($0)%" } ?? "—")
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
            }
            ProgressView(value: Double(pct ?? 0), total: 100)
            HStack {
                Text(arabic ? "التجديد القادم" : "Next reset")
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                Spacer()
                Text(reset.isEmpty ? "—" : reset)
                    .font(.system(size: 10, design: .monospaced))
            }
        }
    }

    @ViewBuilder
    private var homeScreenBody: some View {
        if let snap = entry.snapshot, !snap.accounts.isEmpty {
            switch family {
            case .systemSmall: smallView(snap)
            case .systemLarge: largeView(snap)
            default: mediumView(snap)
            }
        } else {
            VStack(alignment: .leading, spacing: 6) {
                Text(arabic ? "الاستخدام والحدود" : "Usage & Limits")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(rgba(.textPrimary))
                Spacer()
                Text(arabic ? "افتح تطبيق تمّا لمزامنة حدود المزوّدين." : "Open Tamma to sync provider limits from your desktop.")
                    .font(.system(size: 11))
                    .foregroundStyle(rgba(.textSecondary))
                Spacer()
            }
        }
    }

    private func smallView(_ snap: UsageWidgetSnapshotV1) -> some View {
        let top = Array(snap.accounts.prefix(3))
        return VStack(alignment: .leading, spacing: 6) {
            Text(arabic ? "الاستخدام والحدود" : "Usage & Limits")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(rgba(.textPrimary))
            VStack(spacing: 5) {
                ForEach(top) { acc in
                    HStack(spacing: 6) {
                        Circle().fill(stateColor(acc.state)).frame(width: 6, height: 6)
                        Text(acc.label)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(rgba(.textPrimary))
                            .lineLimit(1)
                        Spacer()
                        Text(acc.remainingPercent.map { "\($0)%" } ?? "—")
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundStyle(rgba(.textPrimary))
                    }
                }
            }
            Spacer(minLength: 0)
            Divider().overlay(rgba(.separator))
            HStack {
                Text(arabic ? "اليوم" : "TODAY")
                    .font(.system(size: 8.5, weight: .medium))
                    .foregroundStyle(rgba(.textTertiary))
                Spacer()
                Text(UsageWidgetFormatting.currency(snap.spend.todayUsd))
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(rgba(.textPrimary))
            }
        }
    }

    private func mediumView(_ snap: UsageWidgetSnapshotV1) -> some View {
        let top = Array(snap.accounts.prefix(4))
        return VStack(alignment: .leading, spacing: 8) {
            Text(arabic ? "الاستخدام والحدود" : "Usage & Limits")
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(rgba(.textPrimary))
            HStack(spacing: 8) {
                ForEach(top) { acc in
                    ringTile(acc, compact: true)
                }
            }
            spendRow(snap.spend, showNote: false)
        }
    }

    private func largeView(_ snap: UsageWidgetSnapshotV1) -> some View {
        let top = Array(snap.accounts.prefix(4))
        let rest = Array(snap.accounts.dropFirst(4).prefix(4))
        return VStack(alignment: .leading, spacing: 10) {
            Text(arabic ? "الاستخدام والحدود" : "Usage & Limits")
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(rgba(.textPrimary))
            HStack(spacing: 8) {
                ForEach(top) { acc in
                    ringTile(acc, compact: false)
                }
            }
            if !rest.isEmpty {
                VStack(spacing: 5) {
                    ForEach(rest) { acc in
                        let reset = UsageWidgetFormatting.resetCountdown(acc.resetsAtMs, now: entry.date, arabic: arabic)
                        HStack(spacing: 8) {
                            Circle().fill(stateColor(acc.state)).frame(width: 6, height: 6)
                            Text(acc.label)
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(rgba(.textPrimary))
                                .lineLimit(1)
                            Spacer()
                            if !reset.isEmpty && acc.state != .exhausted {
                                Text(reset)
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(rgba(.textSecondary))
                            }
                            Text(acc.remainingPercent.map { "\($0)%" } ?? "—")
                                .font(.system(size: 11, weight: .medium, design: .monospaced))
                                .foregroundStyle(stateColor(acc.state))
                        }
                    }
                }
            }
            Spacer(minLength: 0)
            spendRow(snap.spend, showNote: true)
        }
    }

    private func ringTile(_ acc: UsageWidgetAccount, compact: Bool) -> some View {
        let reset = UsageWidgetFormatting.resetCountdown(acc.resetsAtMs, now: entry.date, arabic: arabic)
        let frac = Double(acc.remainingPercent ?? 0) / 100.0
        let ringSize: CGFloat = compact ? 42 : 52
        return VStack(spacing: 4) {
            ZStack {
                Circle().stroke(rgba(.separator), lineWidth: 3.8)
                if acc.state == .unknown {
                    Circle().stroke(rgba(.textSecondary).opacity(0.65), style: StrokeStyle(lineWidth: 3.8, dash: [3, 3]))
                } else if frac > 0 {
                    Circle()
                        .trim(from: 0, to: frac)
                        .stroke(acc.state == .active ? rgba(.textPrimary) : stateColor(acc.state), style: StrokeStyle(lineWidth: 3.8, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                }
                Text(acc.remainingPercent.map { "\($0)%" } ?? "—")
                    .font(.system(size: compact ? 10 : 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(acc.state == .unknown ? rgba(.textSecondary) : rgba(.textPrimary))
            }
            .frame(width: ringSize, height: ringSize)
            Text(acc.label)
                .font(.system(size: 10, weight: .medium))
                .foregroundStyle(rgba(.textPrimary))
                .lineLimit(1)
            Text(acc.state == .exhausted ? (arabic ? "مستنفد" : "Exhausted") : acc.state == .unknown ? (arabic ? "غير معروف" : "Unknown") : (reset.isEmpty ? "—" : reset))
                .font(.system(size: 9, design: .monospaced))
                .foregroundStyle(acc.state == .exhausted ? rgba(.danger) : rgba(.textSecondary))
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 6)
        .padding(.horizontal, 4)
        .background(rgba(.surfaceRaised))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private func spendRow(_ spend: UsageWidgetSpend, showNote: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text("\(arabic ? "اليوم" : "Today") \(UsageWidgetFormatting.currency(spend.todayUsd))")
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(rgba(.textPrimary))
                Spacer()
                Text("\(arabic ? "٧ أيام" : "7d") \(UsageWidgetFormatting.currency(spend.weekUsd))")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(rgba(.textSecondary))
            }
            if showNote {
                Text(arabic ? "تكلفة مكافئة لواجهة API وليست سعر الخطة." : "API-equivalent usage, not plan pricing.")
                    .font(.system(size: 9))
                    .foregroundStyle(rgba(.textTertiary))
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(rgba(.surfaceRaised))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }
}
