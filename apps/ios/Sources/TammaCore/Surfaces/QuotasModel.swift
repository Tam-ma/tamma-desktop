import Foundation
import Observation

/// A limit bar fill. Unknown is its own state (hatched) — never rendered as 0%.
public enum LimitFill: Sendable, Equatable {
    case known(Double)
    case unknown

    public var fraction: Double? {
        if case .known(let f) = self { return f }
        return nil
    }
}

public struct PooledLimit: Sendable, Equatable {
    public var window: LimitWindow
    public var fill: LimitFill
    /// Fraction that returns at the next refill (hatched preview), clamped to the used part.
    public var refillPreview: Double?
    public var accountsReporting: Int
    public var accountsTotal: Int
    public var isPartial: Bool { accountsReporting < accountsTotal && accountsReporting > 0 }
}

public struct UsageKPIs: Sendable, Equatable {
    public var tokens: Int
    public var requests: Int
    public var costUSD: Double
    public init(tokens: Int, requests: Int, costUSD: Double) {
        self.tokens = tokens
        self.requests = requests
        self.costUSD = costUSD
    }
}

/// Surface 4 — T3-style unified usage & limits.
@MainActor
@Observable
public final class QuotasModel {
    nonisolated public static let recoveredBadgeCode = "PROVIDER.QUOTA.RECOVERED"
    nonisolated public static let recoveredBadgeWindow: TimeInterval = 6 * 60 * 60

    public var reportsUsageTotals: Bool
    public var accounts: [ProviderAccount]
    public var kpis: UsageKPIs
    public var modelBreakdown: [ModelUsage]
    public var costLines: [CostLine]

    public init(accounts: [ProviderAccount] = [], kpis: UsageKPIs? = nil, modelBreakdown: [ModelUsage] = [], costLines: [CostLine] = []) {
        self.accounts = accounts
        reportsUsageTotals = kpis != nil
        self.kpis = kpis ?? .init(tokens: 0, requests: 0, costUSD: 0)
        self.modelBreakdown = modelBreakdown
        self.costLines = costLines
    }

    /// Pools every account's limit for a window. Accounts that do not report are excluded
    /// from the ratio (and flagged partial); with no reporting account the bar is unknown.
    nonisolated public static func pooled(_ window: LimitWindow, accounts: [ProviderAccount]) -> PooledLimit {
        let limits = accounts.compactMap { $0.limits.first { $0.window == window } }
        let known = limits.compactMap { l -> (Double, Double, Double)? in
            guard let u = l.used, let cap = l.limit, cap > 0 else { return nil }
            return (u, cap, l.refillAtReset ?? 0)
        }
        guard !known.isEmpty else {
            return PooledLimit(window: window, fill: .unknown, refillPreview: nil, accountsReporting: 0, accountsTotal: accounts.count)
        }
        let used = known.reduce(0) { $0 + $1.0 }, cap = known.reduce(0) { $0 + $1.1 }, refill = known.reduce(0) { $0 + $1.2 }
        let fraction = min(max(used / cap, 0), 1)
        return PooledLimit(
            window: window, fill: .known(fraction), refillPreview: refill > 0 ? min(refill / cap, fraction) : nil,
            accountsReporting: known.count, accountsTotal: accounts.count
        )
    }

    public func pooled(_ window: LimitWindow) -> PooledLimit { Self.pooled(window, accounts: accounts) }

    public func recoveredAccounts(now: Date) -> [ProviderAccount] {
        accounts.filter { a in a.recoveredAt.map { now.timeIntervalSince($0) <= Self.recoveredBadgeWindow && now >= $0 } ?? false }
    }

    /// Always all three buckets, in actual → estimated → imputed order.
    public var costBreakdown: [CostLine] {
        CostBucket.allCases.map { b in CostLine(bucket: b, amountUSD: costLines.filter { $0.bucket == b }.reduce(0) { $0 + $1.amountUSD }) }
    }

    public var totalCostUSD: Double { costLines.reduce(0) { $0 + $1.amountUSD } }
}
