import Foundation

/// Projects the synced cache into Live Activity / Dynamic Island operations. Updates fire on
/// state-class changes with a 30 s minimum gap per activity (the client twin of the relay's
/// wake cooldown); starts and ends are never delayed. Always-escalate decisions never offer a
/// lock-screen Accept — only Open.
public struct LiveActivityProjector: Sendable {
    public static let minimumGap: TimeInterval = 30

    public enum Kind: String, Sendable, Codable { case workflowProgress, decisionPending, quotaFailover }
    public enum Action: String, Sendable, Codable { case accept, revise, open, inspect }

    public struct Content: Sendable, Equatable, Codable {
        public var activityId: String
        public var kind: Kind
        public var title: String
        public var detail: String
        public var progressPercent: Int?
        public var deepLink: String
        public var actions: [Action]
        public var stateClass: String
    }

    public enum Operation: Sendable, Equatable {
        case start(Content)
        case update(Content)
        case end(activityId: String)
    }

    private var tracked: [String: (content: Content, lastUpdate: Date)] = [:]
    private var deferred: Set<String> = []

    public init() {}

    public static func desired(workflows: [Workflow], decisions: [Decision], failovers: [String: String]) -> [Content] {
        var out: [Content] = []
        for w in workflows where w.isLive {
            let stage = w.stages.first { $0.status == .active }?.name ?? w.state.rawValue
            out.append(Content(
                activityId: "wf:\(w.id)", kind: .workflowProgress, title: w.title, detail: stage,
                progressPercent: w.progressPercent, deepLink: "tamma://workflows/\(w.id)", actions: [.open],
                stateClass: "\(w.state.rawValue)/\(stage)"
            ))
        }
        for d in decisions where d.isPending {
            out.append(Content(
                activityId: "dec:\(d.id)", kind: .decisionPending, title: d.title,
                detail: d.alwaysEscalate ? "Always escalates — open to decide" : d.summary,
                progressPercent: nil, deepLink: "tamma://inbox/\(d.id)",
                actions: lockScreenActions(for: d), stateClass: "pending/r\(d.revision)"
            ))
        }
        for (account, detail) in failovers.sorted(by: { $0.key < $1.key }) {
            out.append(Content(
                activityId: "qf:\(account)", kind: .quotaFailover, title: "Switched account", detail: detail,
                progressPercent: nil, deepLink: "tamma://quotas", actions: [.inspect], stateClass: detail
            ))
        }
        return out
    }

    /// Never a lock-screen Accept on always-escalate floors, computer-only approvals, or multi-decider votes.
    public static func lockScreenActions(for d: Decision) -> [Action] {
        d.alwaysEscalate || d.computerOnlyKind != nil || d.isMultiDecider ? [.open] : [.accept, .revise, .open]
    }

    public mutating func project(_ desired: [Content], now: Date) -> [Operation] {
        var ops: [Operation] = []
        let wanted = Dictionary(desired.map { ($0.activityId, $0) }, uniquingKeysWith: { a, _ in a })
        for id in tracked.keys.sorted() where wanted[id] == nil {
            tracked[id] = nil
            deferred.remove(id)
            ops.append(.end(activityId: id))
        }
        for content in desired {
            guard let prev = tracked[content.activityId] else {
                tracked[content.activityId] = (content, now)
                ops.append(.start(content))
                continue
            }
            let changed = prev.content.stateClass != content.stateClass || prev.content != content
            guard changed || deferred.contains(content.activityId) else { continue }
            if now.timeIntervalSince(prev.lastUpdate) >= Self.minimumGap {
                tracked[content.activityId] = (content, now)
                deferred.remove(content.activityId)
                ops.append(.update(content))
            } else {
                tracked[content.activityId] = (content, prev.lastUpdate)
                deferred.insert(content.activityId)
            }
        }
        return ops
    }
}
