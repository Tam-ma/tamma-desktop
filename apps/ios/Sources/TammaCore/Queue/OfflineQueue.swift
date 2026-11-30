import Foundation

/// The six-state offline queue taxonomy (`queued-local → sending → delivered → acked | failed |
/// superseded`), identical to `@tamma/saqr-protocol/queue` and `SaqrOfflineQueue` in Rust.
public enum QueueState: String, Sendable, Codable, CaseIterable {
    case queuedLocal = "queued-local"
    case sending, delivered, acked, failed, superseded

    public var isTerminal: Bool { self == .acked || self == .failed || self == .superseded }

    /// Rendered copy (UX §5.2).
    public var copy: String {
        switch self {
        case .queuedLocal: "On your phone — will send when connected"
        case .sending: "Sending…"
        case .delivered: "Delivered to workstation"
        case .acked: "Applied"
        case .failed: "Failed"
        case .superseded: "Not sent — a newer prompt replaced it"
        }
    }

    public var symbol: String {
        switch self {
        case .queuedLocal: "iphone"
        case .sending: "arrow.up.circle"
        case .delivered: "tray.and.arrow.down"
        case .acked: "checkmark.circle"
        case .failed: "exclamationmark.triangle"
        case .superseded: "arrow.uturn.backward.circle"
        }
    }

    public func canTransition(to next: QueueState) -> Bool {
        switch (self, next) {
        case (.queuedLocal, .sending), (.queuedLocal, .superseded), (.queuedLocal, .failed),
             (.sending, .queuedLocal), (.sending, .delivered), (.sending, .acked), (.sending, .failed),
             (.delivered, .acked), (.delivered, .failed),
             (.failed, .queuedLocal):
            true
        default:
            false
        }
    }
}

public enum QueueFailureCode: String, Sendable, Codable {
    case conflict, rejected
    case expiredNotDelivered = "expired-not-delivered"
    case deliveryUnconfirmed = "delivery-unconfirmed"
    case refused
    case tooLarge = "too-large"
}

public struct QueueFailure: Sendable, Equatable, Codable {
    public var code: QueueFailureCode
    /// Verbatim daemon/relay reason — never a generic "failed".
    public var reason: String
    public var retryable: Bool
    public var conflictBy: String?
    public var conflictAt: Date?
    public init(code: QueueFailureCode, reason: String, retryable: Bool, conflictBy: String? = nil, conflictAt: Date? = nil) {
        self.code = code
        self.reason = reason
        self.retryable = retryable
        self.conflictBy = conflictBy
        self.conflictAt = conflictAt
    }

    public var displayIssue: CompanionIssue {
        let diagnostic = CompanionIssue(code: reason)
        if diagnostic.code != "APP.UNKNOWN" { return diagnostic }
        switch code {
        case .conflict: return .init(code: "QUEUE.CONFLICT")
        case .expiredNotDelivered: return .init(code: "QUEUE.EXPIRED")
        case .tooLarge: return .init(code: "QUEUE.TOO_LARGE")
        case .refused, .rejected: return .init(code: "REMOTE.COMMAND_FAILED")
        case .deliveryUnconfirmed: return .init(code: "QUEUE.DELIVERY_UNCONFIRMED")
        }
    }

    public static let expiredNotDelivered = QueueFailure(code: .expiredNotDelivered, reason: "expired — not delivered", retryable: false)
}

public enum SupersedePolicy: Sendable { case never, latestWins }

public struct QueueItem: Identifiable, Sendable, Equatable, Codable {
    public var id: String { commandId }
    public var commandId: String
    public var kind: String
    public var targetKey: String
    public var payload: String
    public var expectedRevision: Int?
    public var order: Int
    public var createdAt: Date
    public var updatedAt: Date
    public var state: QueueState
    public var attempts: Int
    public var receiptId: String?
    public var failure: QueueFailure?
    public var supersededBy: String?
    public var history: [Transition]

    public struct Transition: Sendable, Equatable, Codable {
        public var state: QueueState
        public var at: Date
    }

    /// Never left the phone: editable and supersedable.
    public var isEditable: Bool { state == .queuedLocal && attempts == 0 }
}

public struct QueueError: Error, Sendable, Equatable {
    public let code: String
    public let message: String
    static let unknown = QueueError(code: "QUEUE.UNKNOWN_COMMAND", message: "no queued command has this id")
    static let illegal = QueueError(code: "QUEUE.ILLEGAL_TRANSITION", message: "this queue transition is not allowed")
}

/// Durable, idempotent, ordered offline queue. Persist ``snapshot()`` after every mutation.
public struct OfflineQueue: Sendable, Equatable, Codable {
    public static let defaultLocalTTL: TimeInterval = 24 * 60 * 60
    public private(set) var items: [QueueItem] = []
    private var nextOrder = 0
    public var localTTL: TimeInterval

    public init(localTTL: TimeInterval = OfflineQueue.defaultLocalTTL) {
        self.localTTL = localTTL
    }

    /// Restores a snapshot; an item found mid-`sending` returns to `queued-local` (same id).
    public static func restore(_ data: Data, now: Date) throws -> OfflineQueue {
        var q = try JSONDecoder().decode(OfflineQueue.self, from: data)
        for i in q.items.indices where q.items[i].state == .sending {
            try q.transition(i, to: .queuedLocal, now: now)
        }
        q.nextOrder = max(q.nextOrder, (q.items.map(\.order).max() ?? -1) + 1)
        return q
    }

    public func snapshot() throws -> Data { try JSONEncoder().encode(self) }

    public var ordered: [QueueItem] { items.sorted { ($0.order, $0.createdAt) < ($1.order, $1.createdAt) } }

    public func pending(targetKey: String? = nil) -> [QueueItem] {
        ordered.filter { !$0.state.isTerminal && (targetKey == nil || $0.targetKey == targetKey) }
    }

    public func item(_ commandId: String) -> QueueItem? { items.first { $0.commandId == commandId } }

    public var nextReady: QueueItem? { ordered.first { $0.state == .queuedLocal } }

    @discardableResult
    public mutating func enqueue(
        commandId: String, kind: String, targetKey: String, payload: String,
        expectedRevision: Int? = nil, supersede: SupersedePolicy, now: Date
    ) throws -> QueueItem {
        do { try ZeroPtyGuard.assertNotTerminal(kind) } catch { throw QueueError(code: error.code, message: error.message) }
        if let existing = item(commandId) {
            guard existing.kind == kind, existing.targetKey == targetKey, existing.payload == payload else {
                throw QueueError(code: "QUEUE.COMMAND_ID_REUSED", message: "this command id was already used for a different command")
            }
            return existing
        }
        if supersede == .latestWins {
            for i in items.indices where items[i].kind == kind && items[i].targetKey == targetKey && items[i].isEditable {
                try transition(i, to: .superseded, now: now)
                items[i].supersededBy = commandId
            }
        }
        let item = QueueItem(
            commandId: commandId, kind: kind, targetKey: targetKey, payload: payload, expectedRevision: expectedRevision,
            order: nextOrder, createdAt: now, updatedAt: now, state: .queuedLocal, attempts: 0,
            history: [.init(state: .queuedLocal, at: now)]
        )
        nextOrder += 1
        items.append(item)
        return item
    }

    public mutating func edit(_ commandId: String, payload: String, now: Date) throws {
        let i = try index(commandId)
        guard items[i].isEditable else {
            throw QueueError(code: "QUEUE.NOT_EDITABLE", message: "already sent — it may be on the workstation")
        }
        items[i].payload = payload
        items[i].updatedAt = now
    }

    public mutating func markSending(_ commandId: String, now: Date) throws {
        let i = try index(commandId)
        try transition(i, to: .sending, now: now)
        items[i].attempts += 1
    }

    public mutating func requeue(_ commandId: String, now: Date) throws {
        try transition(try index(commandId), to: .queuedLocal, now: now)
    }

    public mutating func markDelivered(_ commandId: String, now: Date) throws {
        let i = try index(commandId)
        if items[i].state == .delivered || items[i].state == .acked { return }
        try transition(i, to: .delivered, now: now)
    }

    public mutating func markAcked(_ commandId: String, receiptId: String, now: Date) throws {
        let i = try index(commandId)
        if items[i].state == .acked {
            guard items[i].receiptId == receiptId else { throw QueueError.illegal }
            return
        }
        try transition(i, to: .acked, now: now)
        items[i].receiptId = receiptId
        items[i].failure = nil
    }

    public mutating func markFailed(_ commandId: String, failure: QueueFailure, now: Date) throws {
        let i = try index(commandId)
        try transition(i, to: .failed, now: now)
        items[i].failure = failure
    }

    public mutating func retry(_ commandId: String, now: Date) throws {
        let i = try index(commandId)
        guard items[i].failure?.retryable == true else {
            throw QueueError(code: "QUEUE.NOT_RETRYABLE", message: "this failure cannot be retried")
        }
        try transition(i, to: .queuedLocal, now: now)
        items[i].failure = nil
    }

    /// Fails never-sent items older than the local TTL as `expired — not delivered`.
    @discardableResult
    public mutating func expire(now: Date) -> [QueueItem] {
        var out: [QueueItem] = []
        for i in items.indices where items[i].state == .queuedLocal && now.timeIntervalSince(items[i].createdAt) >= localTTL {
            if (try? transition(i, to: .failed, now: now)) != nil {
                items[i].failure = .expiredNotDelivered
                out.append(items[i])
            }
        }
        return out
    }

    private func index(_ commandId: String) throws -> Int {
        guard let i = items.firstIndex(where: { $0.commandId == commandId }) else { throw QueueError.unknown }
        return i
    }

    private mutating func transition(_ i: Int, to next: QueueState, now: Date) throws {
        guard items[i].state.canTransition(to: next) else { throw QueueError.illegal }
        items[i].state = next
        items[i].updatedAt = now
        items[i].history.append(.init(state: next, at: now))
    }
}
