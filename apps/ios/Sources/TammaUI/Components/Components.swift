import SwiftUI
import TammaCore

/// LAN / Tailscale / Tunnel / Relay / Offline.
public struct RoutePill: View {
    let status: RouteStatus
    public init(status: RouteStatus) { self.status = status }

    public var body: some View {
        HStack(spacing: 6) {
            Image(systemName: symbol).imageScale(.small)
            L(status.label).font(.footnote.weight(.semibold))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .foregroundStyle(Token(status.isLive ? .textPrimary : .warning))
        .background(.token(.surfaceRaised), in: Capsule())
        .overlay(Capsule().strokeBorder(.token(.separator)))
        .tapTarget()
        .accessibilityElement(children: .combine)
        .accessibilityLabel(L("Route") + Text(verbatim: " · ") + L(status.label))
    }

    private var symbol: String {
        if case .connected(let k) = status { return k.symbol }
        return "wifi.slash"
    }
}

/// Diagonal hatching: unknown limits and refill previews.
struct Hatch: View {
    var spacing: CGFloat = 6
    var body: some View {
        Canvas { ctx, size in
            var path = Path()
            var x: CGFloat = -size.height
            while x < size.width {
                path.move(to: CGPoint(x: x, y: size.height))
                path.addLine(to: CGPoint(x: x + size.height, y: 0))
                x += spacing
            }
            ctx.stroke(path, with: .style(.token(.hatch)), lineWidth: 1.5)
        }
        .accessibilityHidden(true)
    }
}

/// A pooled limit bar: solid used fraction, hatched refill preview, fully hatched when unknown
/// (never drawn as 0%).
public struct LimitBar: View {
    let limit: PooledLimit
    public init(limit: PooledLimit) { self.limit = limit }

    public var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(limit.window.label).font(.subheadline.weight(.semibold))
                Spacer()
                switch limit.fill {
                case .known(let f): Text(f, format: .percent.precision(.fractionLength(0))).font(.subheadline.monospacedDigit())
                case .unknown: L("Unknown").font(.subheadline).foregroundStyle(.token(.textSecondary))
                }
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    RoundedRectangle(cornerRadius: 4).fill(.token(.surfaceRaised))
                    switch limit.fill {
                    case .unknown:
                        Hatch().clipShape(RoundedRectangle(cornerRadius: 4))
                    case .known(let f):
                        RoundedRectangle(cornerRadius: 4).fill(.token(.orcAccent)).frame(width: geo.size.width * f)
                        if let refill = limit.refillPreview {
                            Hatch()
                                .frame(width: geo.size.width * refill)
                                .offset(x: geo.size.width * (f - refill))
                                .clipShape(RoundedRectangle(cornerRadius: 4))
                        }
                    }
                }
            }
            .frame(height: 10)
            if limit.isPartial {
                Text("\(limit.accountsReporting) of \(limit.accountsTotal) accounts reporting")
                    .font(.caption).foregroundStyle(.token(.textSecondary))
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityText)
    }

    private var accessibilityText: String {
        switch limit.fill {
        case .known(let f): "\(limit.window.label) limit \(Int((f * 100).rounded())) percent used"
        case .unknown: "\(limit.window.label) limit unknown"
        }
    }
}

public struct QueueStateBadge: View {
    let state: QueueState
    public init(state: QueueState) { self.state = state }
    public var body: some View {
        Label { L(state.copy) } icon: { Image(systemName: state.symbol) }
            .font(.caption)
            .foregroundStyle(Token(state == .failed ? .danger : .textSecondary))
    }
}

/// The 4-character SAS, large and monospaced, read out character by character.
public struct SASCodeView: View {
    let code: String
    public init(code: String) { self.code = code }
    public var body: some View {
        HStack(spacing: 10) {
            ForEach(Array(code.enumerated()), id: \.offset) { _, ch in
                Text(String(ch))
                    .font(.system(.largeTitle, design: .monospaced).weight(.bold))
                    .frame(minWidth: 52, minHeight: 64)
                    .background(.token(.surfaceRaised), in: RoundedRectangle(cornerRadius: 10))
            }
        }
        .environment(\.layoutDirection, .leftToRight) // codes never mirror
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Pairing code \(PairingController.spoken(code))")
    }
}

/// 70–100 dial with always-escalate ticks; shows the pending request without applying it.
public struct AutonomyDialView: View {
    let dial: AutonomyDial
    let onRequest: (Int) -> Void
    @State private var draft: Double

    public init(dial: AutonomyDial, onRequest: @escaping (Int) -> Void) {
        self.dial = dial
        self.onRequest = onRequest
        _draft = State(initialValue: Double(dial.requested ?? dial.confirmed))
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                L("Autonomy").font(.headline)
                Spacer()
                Text("\(dial.confirmed)").font(.headline.monospacedDigit())
            }
            Slider(value: $draft, in: 70...100, step: 1) { L("Autonomy") } onEditingChanged: { editing in
                if !editing { onRequest(Int(draft)) }
            }
            .tint(Color.orc)
            .frame(minHeight: QuietStudio.minimumTapTarget)
            GeometryReader { geo in
                ForEach(dial.escalateTicks, id: \.self) { tick in
                    Rectangle().fill(.token(.warning)).frame(width: 2, height: 8)
                        .offset(x: geo.size.width * CGFloat(tick - 70) / 30)
                }
            }
            .frame(height: 8)
            .accessibilityHidden(true)
            if dial.isPending, let r = dial.requested {
                Label { Text("\(r) — ") + L("Waiting for workstation") } icon: { Image(systemName: "clock") }
                    .font(.caption).foregroundStyle(.token(.textSecondary))
            }
        }
    }
}

public struct SteerCardView: View {
    let card: SteerCard
    let onToggle: () -> Void
    public var body: some View {
        Button(action: onToggle) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 8) {
                    Circle().fill(Token(card.isDirectSteer ? .directSteer : .orcAccent)).frame(width: 8, height: 8)
                    Text(card.title).font(.subheadline.weight(.semibold))
                    if card.isSilent { Image(systemName: "bell.slash").imageScale(.small).foregroundStyle(.token(.textTertiary)) }
                    Spacer()
                    Image(systemName: card.isExpanded ? "chevron.up" : "chevron.down").imageScale(.small)
                }
                if card.isExpanded { Text(card.summary).font(.footnote).foregroundStyle(.token(.textSecondary)) }
            }
            .tapTarget()
        }
        .buttonStyle(.plain)
        .quietCard()
        .accessibilityHint(card.isExpanded ? "Collapse sub-thread" : "Expand sub-thread")
    }
}
