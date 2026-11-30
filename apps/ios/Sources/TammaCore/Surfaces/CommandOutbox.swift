import Foundation
import Observation

/// The single path from any surface to the workstation: holdable commands go through the
/// durable offline queue, live-only commands require a live route, and every command passes
/// the zero-PTY guard first.
@MainActor
@Observable
public final class CommandOutbox {
    public private(set) var queue: OfflineQueue
    public var routes: RouteManager
    /// Live commands handed to the transport (method, command id), newest last.
    public private(set) var liveLog: [(method: String, commandId: String)] = []
    @ObservationIgnored public var saveQueue: ((OfflineQueue) -> Void)?
    public func restoreQueue(_ value: OfflineQueue) { queue = value }
    @ObservationIgnored private let clock: @Sendable () -> Date
    @ObservationIgnored private let newId: @Sendable () -> String

    public init(
        queue: OfflineQueue = OfflineQueue(), routes: RouteManager = RouteManager(),
        clock: @escaping @Sendable () -> Date = { Date() },
        newId: @escaping @Sendable () -> String = { MobileTransport.commandID() }
    ) {
        self.queue = queue
        self.routes = routes
        self.clock = clock
        self.newId = newId
    }

    public var now: Date { clock() }
    public var routeStatus: RouteStatus { routes.status }

    @discardableResult
    public func enqueue(kind: String, targetKey: String, payload: String, expectedRevision: Int? = nil, supersede: SupersedePolicy) throws -> QueueItem {
        let item = try queue.enqueue(
            commandId: newId(), kind: kind, targetKey: targetKey, payload: payload,
            expectedRevision: expectedRevision, supersede: supersede, now: clock()
        )
        saveQueue?(queue)
        return item
    }

    /// Sends a live-only command: refused offline (`REMOTE.LIVE_REQUIRED`) and for anything
    /// terminal-shaped (`REMOTE.PTY_FORBIDDEN`) or off the allowlist.
    @discardableResult
    public func sendLive(method: String) throws(SaqrError) -> String {
        _ = try ZeroPtyGuard.check(method)
        guard routes.status.isLive else {
            throw SaqrError(code: "REMOTE.LIVE_REQUIRED", message: "this needs a live connection to your workstation")
        }
        let id = newId()
        liveLog.append((method, id))
        return id
    }

    public func mutateQueue(_ body: (inout OfflineQueue, Date) throws -> Void) rethrows {
        let previous = queue
        try body(&queue, clock())
        if previous != queue { saveQueue?(queue) }
    }
}
