import SwiftUI

/// Exact Juice Quiet Studio visual tokens (Dark + Light adaptive) for Tamma macOS widgets.
public enum QuietStudioWidgetTheme {
    public static func widgetBackground(size: WidgetSurfaceKind, scheme: ColorScheme) -> Color {
        switch (size, scheme) {
        case (.small, .dark): Color(hex: 0x22222A)
        case (.medium, .dark): Color(hex: 0x1B1B1F)
        case (.large, .dark): Color(hex: 0x101016)
        case (.popover, .dark): Color(hex: 0x1B1B1F)
        case (_, .light): Color(hex: 0xFFFFFF)
        @unknown default: Color(hex: 0x1B1B1F)
        }
    }

    public static func tileBackground(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.025) : Color(hex: 0xFAFAFA)
    }

    public static func border(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0x2A2B30) : Color(hex: 0xE5E5E8)
    }

    public static func rowRule(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0x28282E) : Color(hex: 0xE8E8ED)
    }

    public static func track(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0x303038) : Color(hex: 0xEEEEEE)
    }

    public static func textPrimary(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0xF5F5F8) : Color(hex: 0x0E0F11)
    }

    public static func textSecondary(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0x88888E) : Color(hex: 0x77777F)
    }

    public static func textMuted(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(hex: 0x66666D) : Color(hex: 0x8C8C96)
    }

    public static let accent = Color(hex: 0x8F7FF7)
    public static let teal = Color(hex: 0x3CC9B6)

    public static func statusColor(_ state: WidgetAccountState, _ scheme: ColorScheme) -> Color {
        switch (state, scheme) {
        case (.active, .dark): Color(hex: 0x5CCB8A)
        case (.active, .light): Color(hex: 0x21874C)
        case (.low, .dark): Color(hex: 0xE8B65A)
        case (.low, .light): Color(hex: 0xA66F12)
        case (.exhausted, .dark): Color(hex: 0xF07A7A)
        case (.exhausted, .light): Color(hex: 0xC23B3B)
        case (.unknown, _): Color(hex: 0x88888E)
        @unknown default: Color(hex: 0x88888E)
        }
    }

    public static func ringStroke(_ state: WidgetAccountState, _ scheme: ColorScheme) -> Color {
        switch state {
        case .active: textPrimary(scheme)
        case .low: statusColor(.low, scheme)
        case .exhausted: statusColor(.exhausted, scheme)
        case .unknown: Color(hex: 0x88888E)
        }
    }
}

public enum WidgetSurfaceKind {
    case small, medium, large, popover
}

extension Color {
    public init(hex: UInt32, alpha: Double = 1.0) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255.0,
            green: Double((hex >> 8) & 0xFF) / 255.0,
            blue: Double(hex & 0xFF) / 255.0,
            opacity: alpha
        )
    }
}

/// Subtle 14pt architectural graph-paper grid texture matching the Quiet Studio widget surface.
public struct QuietStudioGridBackground: View {
    let kind: WidgetSurfaceKind
    @Environment(\.colorScheme) private var scheme

    public init(kind: WidgetSurfaceKind) {
        self.kind = kind
    }

    public var body: some View {
        ZStack {
            QuietStudioWidgetTheme.widgetBackground(size: kind, scheme: scheme)
            Canvas { context, size in
                let step: CGFloat = 14
                var path = Path()
                var x: CGFloat = 0
                while x <= size.width {
                    path.move(to: CGPoint(x: x, y: 0))
                    path.addLine(to: CGPoint(x: x, y: size.height))
                    x += step
                }
                var y: CGFloat = 0
                while y <= size.height {
                    path.move(to: CGPoint(x: 0, y: y))
                    path.addLine(to: CGPoint(x: size.width, y: y))
                    y += step
                }
                let line = scheme == .dark ? Color.white.opacity(0.025) : Color(hex: 0x0E0F11, alpha: 0.028)
                context.stroke(path, with: .color(line), lineWidth: 1)
            }
        }
    }
}

/// 360° circular ring gauge matching Juice's Quiet Studio design (dashed stroke for Unknown).
public struct UsageRingGaugeView: View {
    let account: WidgetAccount
    var size: CGFloat = 56
    var lineWidth: CGFloat = 4.2
    @Environment(\.colorScheme) private var scheme

    public init(account: WidgetAccount, size: CGFloat = 56, lineWidth: CGFloat = 4.2) {
        self.account = account
        self.size = size
        self.lineWidth = lineWidth
    }

    private var fraction: Double {
        guard let rem = account.remainingPercent else { return 0 }
        return min(1, max(0, Double(rem) / 100.0))
    }

    public var body: some View {
        ZStack {
            Circle()
                .stroke(QuietStudioWidgetTheme.track(scheme), lineWidth: lineWidth)

            if account.state == .unknown {
                Circle()
                    .stroke(
                        Color(hex: 0x88888E).opacity(0.7),
                        style: StrokeStyle(lineWidth: lineWidth, lineCap: .butt, dash: [4, 4])
                    )
            } else if fraction > 0 {
                Circle()
                    .trim(from: 0, to: fraction)
                    .stroke(
                        QuietStudioWidgetTheme.ringStroke(account.state, scheme),
                        style: StrokeStyle(lineWidth: lineWidth, lineCap: .round)
                    )
                    .rotationEffect(.degrees(-90))
            }

            Text(account.remainingPercent.map { "\($0)%" } ?? "—")
                .font(.system(size: size * 0.22, weight: .medium, design: .monospaced))
                .foregroundStyle(
                    account.state == .unknown
                        ? QuietStudioWidgetTheme.textSecondary(scheme)
                        : QuietStudioWidgetTheme.textPrimary(scheme)
                )
                .minimumScaleFactor(0.7)
        }
        .frame(width: size, height: size)
    }
}

public struct UsageAccountTileView: View {
    let account: WidgetAccount
    let now: Date
    var compact: Bool = false
    @Environment(\.colorScheme) private var scheme

    public init(account: WidgetAccount, now: Date, compact: Bool = false) {
        self.account = account
        self.now = now
        self.compact = compact
    }

    public var body: some View {
        let reset = UsageWidgetFormatting.resetCountdown(account.resetsAtMs, now: now)
        let dot = QuietStudioWidgetTheme.statusColor(account.state, scheme)
        VStack(spacing: compact ? 4 : 6) {
            UsageRingGaugeView(account: account, size: compact ? 46 : 56, lineWidth: compact ? 3.8 : 4.2)
            HStack(spacing: 4) {
                Circle().fill(dot).frame(width: 5, height: 5)
                Text(account.label)
                    .font(.system(size: compact ? 10 : 11, weight: .medium))
                    .foregroundStyle(QuietStudioWidgetTheme.textPrimary(scheme))
                    .lineLimit(1)
            }
            Text(subtitleText(reset: reset))
                .font(.system(size: compact ? 9 : 10, design: .monospaced))
                .foregroundStyle(
                    account.state == .exhausted
                        ? QuietStudioWidgetTheme.statusColor(.exhausted, scheme)
                        : QuietStudioWidgetTheme.textSecondary(scheme)
                )
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, compact ? 8 : 10)
        .padding(.horizontal, 6)
        .background(QuietStudioWidgetTheme.tileBackground(scheme))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(QuietStudioWidgetTheme.border(scheme), lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: 12))
    }

    private func subtitleText(reset: String) -> String {
        switch account.state {
        case .exhausted: return "Exhausted"
        case .unknown: return "Unknown"
        case .active, .low: return reset.isEmpty ? (account.windowLabel ?? "—") : reset
        }
    }
}
