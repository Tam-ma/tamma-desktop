import Foundation
import Observation

/// The app's composition root: one outbox, five surface models, one navigation selection.
@MainActor
@Observable
public final class CompanionStore {
    public let bridge: any SaqrBridge
    public let outbox: CommandOutbox
    public let inbox: InboxModel
    public let threads: ThreadsModel
    public let workflows: WorkflowsModel
    public let quotas: QuotasModel
    public let settings: SettingsModel
    public var navigation = NavigationSelection()
    public var language: AppLanguage = .english
    @ObservationIgnored public var liveActivities = LiveActivityProjector()

    public init(bridge: any SaqrBridge = ReferenceSaqrBridge(), outbox: CommandOutbox = CommandOutbox()) {
        self.bridge = bridge
        self.outbox = outbox
        inbox = InboxModel(outbox: outbox)
        threads = ThreadsModel(outbox: outbox)
        workflows = WorkflowsModel(outbox: outbox)
        quotas = QuotasModel()
        settings = SettingsModel(outbox: outbox, bridge: bridge)
    }

    public func updateLayout(_ ctx: LayoutContext) { navigation.apply(ctx) }

    /// Live Activity operations for the current cache (30 s throttled per activity).
    public func projectLiveActivities() -> [LiveActivityProjector.Operation] {
        let desired = LiveActivityProjector.desired(workflows: workflows.workflows, decisions: inbox.decisions, failovers: [:])
        return liveActivities.project(desired, now: outbox.now)
    }

    /// Every remote surface the app exposes — by construction none is a terminal.
    nonisolated public static let exposedSurfaces = CompanionSurface.allCases
}

/// EN (LTR) and AR (RTL) — layout mirrors through the SwiftUI layout direction.
public enum AppLanguage: String, Sendable, CaseIterable, Codable {
    case english = "en", arabic = "ar"
    public var isRightToLeft: Bool { self == .arabic }
    public var lawhLang: String { rawValue }
}
