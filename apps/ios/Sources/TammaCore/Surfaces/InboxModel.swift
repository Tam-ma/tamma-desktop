import Foundation
import Observation

/// Surface 1 — Inbox: Lawh and Task View decision cards.
@MainActor
@Observable
public final class InboxModel {
    public enum InboxError: Error, Equatable {
        case unknownDecision
        case alreadyDecided
        /// Always-escalate floors require an explicit acknowledgement before any verdict.
        case floorNotAcknowledged
        /// Package installs and changed commands are approved in Tamma Desktop on the computer.
        case computerOnlyApproval
    }

    public enum SkipReason: String, Sendable, Equatable { case alwaysEscalate, computerOnly, multiDecider, notPending }

    public struct BulkResult: Sendable, Equatable {
        public var approved: [String]
        public var skipped: [String: SkipReason]
    }

    /// "Already decided by desktop at 14:05" — shown when a CAS check loses.
    public struct ConflictBanner: Sendable, Equatable {
        public var decisionId: String
        public var decidedBy: String
        public var decidedAt: Date
        public func message(calendar: Calendar = .current) -> String {
            let c = calendar.dateComponents([.hour, .minute], from: decidedAt)
            let hm = String(format: "%02d:%02d", c.hour ?? 0, c.minute ?? 0)
            return "Already decided by \(decidedBy) at \(hm)"
        }
    }

    public private(set) var decisions: [Decision]
    public private(set) var acknowledgedFloors: Set<String> = []
    public private(set) var conflict: ConflictBanner?
    public var canSubmit: Bool { outbox.routeStatus.isLive }
    public var snoozed: Set<String> = []
    public var settled: [Decision] = []
    public var selectedDecisionId: String?
    @ObservationIgnored private let outbox: CommandOutbox

    public init(outbox: CommandOutbox, decisions: [Decision] = []) {
        self.outbox = outbox
        self.decisions = decisions
    }

    public var pending: [Decision] { decisions.filter(\.isPending) }

    public func decision(_ id: String) -> Decision? { decisions.first { $0.id == id } }

    public func acknowledgeFloor(_ id: String) {
        guard decision(id)?.alwaysEscalate == true else { return }
        acknowledgedFloors.insert(id)
    }

    /// `(approvals so far, approvals required)` for multi-decider agreement.
    public func agreement(_ id: String) -> (have: Int, need: Int) {
        guard let d = decision(id) else { return (0, 0) }
        return (Set(d.approvals).count, d.requiredApprovals)
    }

    /// Queues a verdict with the decision's CAS revision. No optimistic outcome: the row
    /// changes only when the host's decision arrives through sync.
    @discardableResult
    public func respond(_ id: String, verdict: Verdict, feedback: String? = nil, expectedRevision: Int? = nil) throws -> QueueItem {
        guard let d = decision(id) else { throw InboxError.unknownDecision }
        if let expectedRevision, expectedRevision != d.revision {
            throw SaqrError(code: "TASK.REVISION_CONFLICT", message: "The decision changed. Review its latest revision.")
        }
        guard d.isPending else { throw InboxError.alreadyDecided }
        if d.alwaysEscalate && !acknowledgedFloors.contains(id) { throw InboxError.floorNotAcknowledged }
        if d.computerOnlyKind != nil && verdict == .approve { throw InboxError.computerOnlyApproval }
        guard outbox.routeStatus.isLive else {
            throw SaqrError(code: "REMOTE.LIVE_REQUIRED", message: "Connect to the desktop to submit a decision.")
        }
        if verdict == .revise && (feedback ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            throw SaqrError(code: "TASK.FEEDBACK_REQUIRED", message: "Describe the requested changes.")
        }
        let note = feedback.map { ",\"feedback\":" + ReferenceSaqrBridge.jsonString($0) } ?? ""
        return try outbox.enqueue(
            kind: "decision.respond", targetKey: "decision:\(id)",
            payload: "{\"decisionId\":\(ReferenceSaqrBridge.jsonString(id)),\"verdict\":\"\(verdict.rawValue)\",\"expectedRevision\":\(d.revision)\(note)}",
            expectedRevision: d.revision, supersede: .latestWins
        )
    }

    /// Approves every eligible pending decision — always-escalate floors and multi-decider
    /// votes are skipped, never swept up.
    public func bulkApprove(_ ids: [String]) -> BulkResult {
        var result = BulkResult(approved: [], skipped: [:])
        for id in ids {
            guard let d = decision(id), d.isPending else { result.skipped[id] = .notPending; continue }
            if d.alwaysEscalate { result.skipped[id] = .alwaysEscalate; continue }
            if d.computerOnlyKind != nil { result.skipped[id] = .computerOnly; continue }
            if d.isMultiDecider { result.skipped[id] = .multiDecider; continue }
            if (try? respond(id, verdict: .approve)) != nil { result.approved.append(id) } else { result.skipped[id] = .notPending }
        }
        return result
    }

    /// Applies a synced decision row (CAS: never backwards). If the host decided while our
    /// verdict was still queued, that verdict fails as a conflict and the banner explains who won.
    public func apply(remote: Decision) {
        guard let i = decisions.firstIndex(where: { $0.id == remote.id }) else {
            decisions.append(remote)
            return
        }
        guard SyncReconciler.accept(local: decisions[i], incoming: remote) else { return }
        decisions[i] = remote
        guard let outcome = remote.outcome else { return }
        let target = "decision:\(remote.id)"
        for item in outbox.queue.pending(targetKey: target) where item.kind == "decision.respond" {
            let failure = QueueFailure(
                code: .conflict, reason: "already decided by \(outcome.decidedBy)", retryable: false,
                conflictBy: outcome.decidedBy, conflictAt: outcome.decidedAt
            )
            outbox.mutateQueue { q, now in
                if item.state == .queuedLocal {
                    try? q.markSending(item.commandId, now: now)
                }
                try? q.markFailed(item.commandId, failure: failure, now: now)
            }
            conflict = ConflictBanner(decisionId: remote.id, decidedBy: outcome.decidedBy, decidedAt: outcome.decidedAt)
        }
    }

    public func replacePending(_ rows: [Decision]) {
        decisions = rows
        acknowledgedFloors.formIntersection(rows.map(\.id))
    }

    public func dismissConflict() { conflict = nil }
}
