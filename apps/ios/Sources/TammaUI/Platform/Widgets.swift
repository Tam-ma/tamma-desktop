#if canImport(WidgetKit)
import Foundation
import TammaCore
import WidgetKit

public struct QuotaTimelineEntry: TimelineEntry, Sendable {
    public let date: Date
    public let model: QuotaWidgetEntry
}

public struct InboxTimelineEntry: TimelineEntry, Sendable {
    public let date: Date
    public let model: InboxWidgetEntry
}

/// Reads the App Group snapshot the app writes after each sync; planning is in
/// `WidgetTimelinePlanner` (unit-tested in TammaCore).
public struct QuotaTimelineProvider: TimelineProvider {
    let accounts: @Sendable () -> [ProviderAccount]
    public init(accounts: @escaping @Sendable () -> [ProviderAccount]) { self.accounts = accounts }

    public func placeholder(in context: Context) -> QuotaTimelineEntry {
        entries(Date()).first ?? QuotaTimelineEntry(date: Date(), model: QuotaWidgetEntry(date: Date(), limits: [], recovered: false))
    }

    public func getSnapshot(in context: Context, completion: @escaping @Sendable (QuotaTimelineEntry) -> Void) {
        completion(placeholder(in: context))
    }

    public func getTimeline(in context: Context, completion: @escaping @Sendable (Timeline<QuotaTimelineEntry>) -> Void) {
        let now = Date()
        completion(Timeline(entries: entries(now), policy: .after(WidgetTimelinePlanner.nextRefresh(after: now))))
    }

    private func entries(_ now: Date) -> [QuotaTimelineEntry] {
        WidgetTimelinePlanner.quota(now: now, accounts: accounts()).map { QuotaTimelineEntry(date: $0.date, model: $0) }
    }
}

public struct InboxTimelineProvider: TimelineProvider {
    let decisions: @Sendable () -> [Decision]
    public init(decisions: @escaping @Sendable () -> [Decision]) { self.decisions = decisions }

    public func placeholder(in context: Context) -> InboxTimelineEntry {
        entries(Date()).first ?? InboxTimelineEntry(date: Date(), model: InboxWidgetEntry(date: Date(), pendingCount: 0, escalations: 0, previewTitles: []))
    }

    public func getSnapshot(in context: Context, completion: @escaping @Sendable (InboxTimelineEntry) -> Void) {
        completion(placeholder(in: context))
    }

    public func getTimeline(in context: Context, completion: @escaping @Sendable (Timeline<InboxTimelineEntry>) -> Void) {
        let now = Date()
        completion(Timeline(entries: entries(now), policy: .after(WidgetTimelinePlanner.nextRefresh(after: now))))
    }

    private func entries(_ now: Date) -> [InboxTimelineEntry] {
        WidgetTimelinePlanner.inbox(now: now, decisions: decisions()).map { InboxTimelineEntry(date: $0.date, model: $0) }
    }
}
#endif
