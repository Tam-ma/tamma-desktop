import Testing
@testable import TammaCore

@Suite("Zero-PTY contract")
struct ZeroPtyTests {
    static let terminalMethods = ["pty.write", "pty.attach", "PTY.lease.acquire", "terminal.open", "shell.exec", "tty.raw", "workspace.pty.spawn", "x.pty"]

    @Test(arguments: terminalMethods)
    func guardRefusesTerminalMethods(method: String) {
        do {
            _ = try ZeroPtyGuard.check(method)
            Issue.record("\(method) allowed")
        } catch { #expect(error.code == "REMOTE.PTY_FORBIDDEN") }
        do {
            _ = try ReferenceSaqrBridge().assertMobileCommandAllowed(method)
            Issue.record("\(method) allowed by bridge")
        } catch { #expect(error.code == "REMOTE.PTY_FORBIDDEN") }
    }

    @Test func noSurfaceRouteOrCommandExposesATerminal() {
        let words = ["pty", "terminal", "shell", "tty", "console"]
        for s in CompanionStore.exposedSurfaces {
            #expect(!words.contains { s.rawValue.contains($0) || s.title.lowercased().contains($0) || s.deepLink.contains($0) })
        }
        for r in RouteKind.allCases { #expect(!words.contains { r.rawValue.contains($0) }) }
        #expect(ZeroPtyGuard.remoteMethods.allSatisfy { !ZeroPtyGuard.isPtyMethod($0.method) })
        #expect(CompanionSurface.allCases.count == 5)
    }

    @MainActor
    @Test func outboxAndQueueRefuseTerminalCommands() {
        let outbox = makeOutbox()
        #expect(throws: SaqrError.ptyForbidden) { try outbox.sendLive(method: "pty.write") }
        #expect(throws: QueueError.self) { try outbox.enqueue(kind: "pty.write", targetKey: "t", payload: "{}", supersede: .never) }
        #expect(outbox.liveLog.isEmpty && outbox.queue.items.isEmpty)
        #expect(throws: SaqrError.self) { try ZeroPtyGuard.checkOffline("task.respond") }
        #expect(throws: Never.self) { try ZeroPtyGuard.checkOffline("orc.prompt") }
    }
}
