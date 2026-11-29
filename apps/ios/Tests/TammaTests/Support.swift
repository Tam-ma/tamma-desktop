import Foundation
@testable import TammaCore

let t0 = Date(timeIntervalSince1970: 1_800_000_000)

var utc: Calendar {
    var c = Calendar(identifier: .gregorian)
    c.timeZone = TimeZone(identifier: "UTC")!
    return c
}

/// A deterministic clock + id source for the outbox.
final class TestClock: @unchecked Sendable {
    private let lock = NSLock()
    private var current: Date
    private var counter = 0
    init(_ start: Date = t0) { current = start }
    var now: Date { lock.withLock { current } }
    func advance(_ s: TimeInterval) { lock.withLock { current = current.addingTimeInterval(s) } }
    func nextId() -> String { lock.withLock { counter += 1; return "cmd_\(String(format: "%08d", counter))" } }
}

@MainActor
func makeOutbox(live: Bool = true, clock: TestClock = TestClock()) -> CommandOutbox {
    var routes = RouteManager()
    routes.configure(.lan, address: "192.168.1.20:7443")
    routes.configure(.relay, address: "wss://relay.example.invalid")
    if live { routes.report(.lan, healthy: true) }
    return CommandOutbox(routes: routes, clock: { clock.now }, newId: { clock.nextId() })
}

func decision(_ id: String, revision: Int = 1, escalate: Bool = false, required: Int = 1, approvals: [String] = []) -> Decision {
    Decision(id: id, title: "Decision \(id)", summary: "s", source: .taskView, projectId: "p1", revision: revision,
             alwaysEscalate: escalate, requiredApprovals: required, approvals: approvals, createdAt: t0)
}

func thread(_ id: String, project: String) -> OrcThread {
    OrcThread(id: id, projectId: project, projectName: project, messages: [],
              steerCards: [SteerCard(id: "s1", title: "Silent", summary: "x", isSilent: true, isExpanded: true)])
}
