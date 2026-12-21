import Foundation

public enum UsageWidgetFreshness: String, Codable, Sendable, Equatable {
    case live, stale, offline
}

public enum UsageWidgetAccountState: String, Codable, Sendable, Equatable {
    case active, low, exhausted, unknown
}

public enum UsageWidgetSpendBasis: String, Codable, Sendable, Equatable {
    case apiEquivalent = "api_equivalent"
    case estimated
    case notReported = "not_reported"
}

public struct UsageWidgetAccount: Codable, Identifiable, Sendable, Equatable {
    public let id: String
    public let provider: String
    public let label: String
    public let state: UsageWidgetAccountState
    public let remainingPercent: Int?
    public let usedPercent: Double?
    public let windowLabel: String?
    public let resetsAtMs: Int64?
    public let stale: Bool

    enum CodingKeys: String, CodingKey {
        case id, provider, label, state, stale
        case remainingPercent = "remaining_percent"
        case usedPercent = "used_percent"
        case windowLabel = "window_label"
        case resetsAtMs = "resets_at_ms"
    }

    public init(
        id: String,
        provider: String,
        label: String,
        state: UsageWidgetAccountState,
        remainingPercent: Int?,
        usedPercent: Double?,
        windowLabel: String?,
        resetsAtMs: Int64?,
        stale: Bool
    ) {
        self.id = id
        self.provider = provider
        self.label = label
        self.state = state
        self.remainingPercent = remainingPercent
        self.usedPercent = usedPercent
        self.windowLabel = windowLabel
        self.resetsAtMs = resetsAtMs
        self.stale = stale
    }
}

public struct UsageWidgetSpend: Codable, Sendable, Equatable {
    public let todayUsd: Double
    public let weekUsd: Double
    public let todayTokens: UInt64
    public let weekTokens: UInt64
    public let basis: UsageWidgetSpendBasis
    public let todayShareOfWeek: Double

    enum CodingKeys: String, CodingKey {
        case todayUsd = "today_usd"
        case weekUsd = "week_usd"
        case todayTokens = "today_tokens"
        case weekTokens = "week_tokens"
        case basis
        case todayShareOfWeek = "today_share_of_week"
    }

    public init(
        todayUsd: Double,
        weekUsd: Double,
        todayTokens: UInt64,
        weekTokens: UInt64,
        basis: UsageWidgetSpendBasis,
        todayShareOfWeek: Double
    ) {
        self.todayUsd = todayUsd
        self.weekUsd = weekUsd
        self.todayTokens = todayTokens
        self.weekTokens = weekTokens
        self.basis = basis
        self.todayShareOfWeek = todayShareOfWeek
    }
}

/// Strictly content-free Usage & Limits widget snapshot (`WidgetSnapshotV1`) shared between
/// `TammaApp` (written on E2EE Saqr `quota.read`) and the WidgetKit extension via App Group.
public struct UsageWidgetSnapshotV1: Codable, Sendable, Equatable {
    public let version: Int
    public let generatedAtMs: Int64
    public let freshness: UsageWidgetFreshness
    public let pooledRemainingPercent: Int?
    public let nextResetAtMs: Int64?
    public let accounts: [UsageWidgetAccount]
    public let spend: UsageWidgetSpend

    enum CodingKeys: String, CodingKey {
        case version, freshness, accounts, spend
        case generatedAtMs = "generated_at_ms"
        case pooledRemainingPercent = "pooled_remaining_percent"
        case nextResetAtMs = "next_reset_at_ms"
    }

    public init(
        version: Int = 1,
        generatedAtMs: Int64,
        freshness: UsageWidgetFreshness,
        pooledRemainingPercent: Int?,
        nextResetAtMs: Int64?,
        accounts: [UsageWidgetAccount],
        spend: UsageWidgetSpend
    ) {
        self.version = version
        self.generatedAtMs = generatedAtMs
        self.freshness = freshness
        self.pooledRemainingPercent = pooledRemainingPercent
        self.nextResetAtMs = nextResetAtMs
        self.accounts = accounts
        self.spend = spend
    }
}

public enum UsageWidgetAppGroupStore {
    public static let appGroupID = "group.app.tamma.companion"
    public static let fileName = "widget-snapshot.v1.json"
    public static let staleAfterMs: Int64 = 10 * 60_000

    public static func containerURL(groupID: String = appGroupID) -> URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: groupID)?
            .appendingPathComponent(fileName)
    }

    public static func save(_ snapshot: UsageWidgetSnapshotV1, to url: URL? = nil) {
        guard let target = url ?? containerURL(),
              let data = try? JSONEncoder().encode(snapshot)
        else { return }
        try? data.write(to: target, options: .atomic)
    }

    public static func load(from url: URL? = nil, now: Date = Date()) -> UsageWidgetSnapshotV1? {
        guard let target = url ?? containerURL(),
              let data = try? Data(contentsOf: target),
              let snap = try? JSONDecoder().decode(UsageWidgetSnapshotV1.self, from: data),
              snap.version == 1
        else { return nil }
        return withEffectiveFreshness(snap, now: now)
    }

    public static func withEffectiveFreshness(_ snap: UsageWidgetSnapshotV1, now: Date = Date()) -> UsageWidgetSnapshotV1 {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let ageMs = max(0, nowMs - snap.generatedAtMs)
        let effective: UsageWidgetFreshness
        if snap.freshness == .offline {
            effective = .offline
        } else if snap.freshness == .stale || ageMs > staleAfterMs {
            effective = .stale
        } else {
            effective = .live
        }
        guard effective != snap.freshness else { return snap }
        return UsageWidgetSnapshotV1(
            version: snap.version,
            generatedAtMs: snap.generatedAtMs,
            freshness: effective,
            pooledRemainingPercent: snap.pooledRemainingPercent,
            nextResetAtMs: snap.nextResetAtMs,
            accounts: snap.accounts,
            spend: snap.spend
        )
    }

    /// Fallback projection from legacy `QuotasModel` when a paired desktop has not yet sent `widget`.
    public static func fromAccounts(_ accounts: [ProviderAccount], totalCostUSD: Double, now: Date = Date()) -> UsageWidgetSnapshotV1 {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let mapped: [UsageWidgetAccount] = accounts.map { acc in
            let primary = acc.limits.first { $0.used != nil && ($0.limit ?? 0) > 0 }
            let rem: Int? = primary.flatMap { l in
                guard let u = l.used, let cap = l.limit, cap > 0 else { return nil }
                return max(0, min(100, Int((100.0 - (u / cap) * 100.0).rounded())))
            }
            let state: UsageWidgetAccountState = switch rem {
            case nil: .unknown
            case 0: .exhausted
            case let v? where v <= 25: .low
            default: .active
            }
            return UsageWidgetAccount(
                id: acc.id,
                provider: acc.provider.lowercased(),
                label: acc.displayName,
                state: state,
                remainingPercent: rem,
                usedPercent: rem.map { Double(100 - $0) },
                windowLabel: primary?.window.rawValue,
                resetsAtMs: nil,
                stale: false
            )
        }
        let reporting = mapped.compactMap(\.remainingPercent)
        let pooled = reporting.isEmpty ? nil : Int((Double(reporting.reduce(0, +)) / Double(reporting.count)).rounded())
        return UsageWidgetSnapshotV1(
            generatedAtMs: nowMs,
            freshness: .live,
            pooledRemainingPercent: pooled,
            nextResetAtMs: nil,
            accounts: mapped,
            spend: UsageWidgetSpend(
                todayUsd: totalCostUSD,
                weekUsd: totalCostUSD,
                todayTokens: 0,
                weekTokens: 0,
                basis: totalCostUSD > 0 ? .estimated : .notReported,
                todayShareOfWeek: totalCostUSD > 0 ? 1.0 : 0.0
            )
        )
    }
}

public enum UsageWidgetFormatting {
    public static func resetCountdown(_ resetsAtMs: Int64?, now: Date = Date(), arabic: Bool = false) -> String {
        guard let resetsAtMs else { return "" }
        let diffSec = Double(resetsAtMs) / 1000.0 - now.timeIntervalSince1970
        if diffSec <= 0 { return arabic ? "الآن" : "now" }
        let mins = max(1, Int((diffSec / 60.0).rounded()))
        let days = mins / 1440
        let hours = (mins % 1440) / 60
        let remMins = mins % 60
        if days > 0 { return arabic ? "\(days)ي \(hours)س" : "\(days)d \(hours)h" }
        if hours > 0 { return arabic ? "\(hours)س \(remMins)د" : "\(hours)h \(remMins)m" }
        return arabic ? "\(mins)د" : "\(mins)m"
    }

    public static func currency(_ usd: Double) -> String {
        usd >= 1000 ? String(format: "$%.0f", usd) : String(format: "$%.2f", usd)
    }

    public static func tokens(_ count: UInt64) -> String {
        let d = Double(count)
        if d >= 1_000_000_000 { return String(format: "%.1fB", d / 1_000_000_000) }
        if d >= 1_000_000 { return String(format: "%.1fM", d / 1_000_000) }
        if d >= 1_000 { return String(format: "%.0fk", d / 1_000) }
        return "\(count)"
    }

    public static func sample(now: Date = Date()) -> UsageWidgetSnapshotV1 {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        return UsageWidgetSnapshotV1(
            generatedAtMs: nowMs,
            freshness: .live,
            pooledRemainingPercent: 78,
            nextResetAtMs: nowMs + 2 * 3_600_000 + 15 * 60_000,
            accounts: [
                UsageWidgetAccount(id: "claude-max", provider: "claude", label: "Claude Max", state: .active, remainingPercent: 78, usedPercent: 22, windowLabel: "5h", resetsAtMs: nowMs + 2 * 3_600_000 + 15 * 60_000, stale: false),
                UsageWidgetAccount(id: "codex", provider: "codex", label: "Codex", state: .active, remainingPercent: 42, usedPercent: 58, windowLabel: "weekly", resetsAtMs: nowMs + 3 * 86_400_000 + 4 * 3_600_000, stale: false),
                UsageWidgetAccount(id: "antigravity", provider: "antigravity", label: "Antigravity", state: .exhausted, remainingPercent: 0, usedPercent: 100, windowLabel: "5h", resetsAtMs: nowMs + 45 * 60_000, stale: false),
                UsageWidgetAccount(id: "kimi", provider: "kimi", label: "Kimi", state: .unknown, remainingPercent: nil, usedPercent: nil, windowLabel: nil, resetsAtMs: nil, stale: false),
            ],
            spend: UsageWidgetSpend(todayUsd: 2.49, weekUsd: 18.40, todayTokens: 412_000, weekTokens: 3_100_000, basis: .apiEquivalent, todayShareOfWeek: 0.135)
        )
    }
}
