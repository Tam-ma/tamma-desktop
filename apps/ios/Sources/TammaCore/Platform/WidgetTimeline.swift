import Foundation

/// WidgetKit timeline models for the Quotas and Inbox widgets — pure data, so the provider in
/// `TammaUI` stays a thin adapter and the planning logic is unit-tested.
public struct QuotaWidgetEntry: Sendable, Equatable {
    public var date: Date
    public var limits: [PooledLimit]
    public var recovered: Bool
    public init(date: Date, limits: [PooledLimit], recovered: Bool) {
        self.date = date
        self.limits = limits
        self.recovered = recovered
    }
}

public struct InboxWidgetEntry: Sendable, Equatable {
    public var date: Date
    public var pendingCount: Int
    public var escalations: Int
    /// Titles only of non-escalating items; always-escalate items show as a count, never as an
    /// actionable row on the home screen.
    public var previewTitles: [String]
    public init(date: Date, pendingCount: Int, escalations: Int, previewTitles: [String]) {
        self.date = date
        self.pendingCount = pendingCount
        self.escalations = escalations
        self.previewTitles = previewTitles
    }
}

public enum WidgetTimelinePlanner {
    public static let refresh: TimeInterval = 15 * 60

    public static func quota(now: Date, accounts: [ProviderAccount]) -> [QuotaWidgetEntry] {
        let limits = LimitWindow.allCases.map { QuotasModel.pooled($0, accounts: accounts) }
        let recovered = accounts.contains { a in a.recoveredAt.map { now.timeIntervalSince($0) <= QuotasModel.recoveredBadgeWindow } ?? false }
        return [QuotaWidgetEntry(date: now, limits: limits, recovered: recovered)]
    }

    public static func inbox(now: Date, decisions: [Decision]) -> [InboxWidgetEntry] {
        let pending = decisions.filter(\.isPending)
        return [InboxWidgetEntry(
            date: now, pendingCount: pending.count, escalations: pending.filter(\.alwaysEscalate).count,
            previewTitles: pending.filter { !$0.alwaysEscalate }.prefix(3).map(\.title)
        )]
    }

    public static func nextRefresh(after now: Date) -> Date { now.addingTimeInterval(refresh) }
}
