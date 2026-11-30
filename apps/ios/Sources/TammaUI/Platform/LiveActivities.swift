#if os(iOS) && canImport(ActivityKit)
@preconcurrency import ActivityKit
import Foundation
import TammaCore

/// Live Activity / Dynamic Island attributes. `actions` never contains `accept` for an
/// always-escalate decision (enforced by `LiveActivityProjector.lockScreenActions`).
public struct TammaActivityAttributes: ActivityAttributes {
    public struct ContentState: Codable, Hashable, Sendable {
        public var title: String
        public var detail: String
        public var progressPercent: Int?
        public var actions: [String]
        public var deepLink: String
    }

    public var activityId: String
    public var kind: String
}

extension TammaActivityAttributes.ContentState {
    init(_ c: LiveActivityProjector.Content) {
        self.init(title: c.title, detail: c.detail, progressPercent: c.progressPercent, actions: c.actions.map(\.rawValue), deepLink: c.deepLink)
    }
}

/// ActivityKit renderer for projector operations (throttling already applied upstream).
@MainActor
public final class ActivityKitPresenter: LiveActivityPresenter {
    private var activities: [String: Activity<TammaActivityAttributes>] = [:]
    public init() {}

    public func apply(_ operations: [LiveActivityProjector.Operation]) async {
        guard ActivityAuthorizationInfo().areActivitiesEnabled else { return }
        for op in operations {
            switch op {
            case .start(let c):
                let attrs = TammaActivityAttributes(activityId: c.activityId, kind: c.kind.rawValue)
                activities[c.activityId] = try? Activity.request(
                    attributes: attrs, content: .init(state: .init(c), staleDate: nil), pushType: nil
                )
            case .update(let c):
                await activities[c.activityId]?.update(.init(state: .init(c), staleDate: nil))
            case .end(let id):
                await activities.removeValue(forKey: id)?.end(nil, dismissalPolicy: .immediate)
            }
        }
    }
}
#endif

#if os(iOS) && canImport(ActivityKit)
@MainActor
public enum ThreadActivityPresenter {
    public static func synchronize(_ state: ThreadActivity.ContentState) async {
        let existing = Activity<ThreadActivity>.activities
        let content = ActivityContent(state: state, staleDate: Date().addingTimeInterval(300))
        if state.rows.isEmpty {
            for activity in existing { await activity.end(nil, dismissalPolicy: .immediate) }
        } else if let activity = existing.first {
            if activity.content.state != state { await activity.update(content) }
        } else if ActivityAuthorizationInfo().areActivitiesEnabled {
            _ = try? Activity.request(attributes: ThreadActivity(), content: content)
        }
    }
}
#endif
