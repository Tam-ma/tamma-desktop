import Foundation
import Testing
@testable import TammaCore

@Suite("Mobile transport")
struct MobileTransportTests {
    @Test @MainActor func authenticatedRouteCanResumeOnRelay() async throws {
        let hints = [RouteHint(kind: .relay, address: "relay"), RouteHint(kind: .lan, address: "lan")]
        var routes = RouteManager()
        var resume = ResumeState()
        let lan = try await MobileTransport.firstAvailable(hints) { $0 }
        routes.configure(lan.kind, address: lan.address)
        routes.report(lan.kind, healthy: true)
        try resume.applied(storeID: "desktop", sequence: 42, snapshot: true)
        let generation = routes.generation
        routes.markAllDown()
        var attempts: [RouteKind] = []
        let next = try await MobileTransport.firstAvailable(hints) { hint in
            attempts.append(hint.kind)
            if hint.kind == .lan { throw URLError(.timedOut) }
            return hint
        }
        #expect(attempts == [.lan, .relay])
        #expect(routes.status == .offline)
        #expect(resume.cursor == SyncCursor(storeId: "desktop", seq: 42))
        routes.configure(next.kind, address: next.address)
        routes.report(next.kind, healthy: true)
        #expect(routes.status == .connected(.relay))
        #expect(routes.generation > generation)
        #expect(throws: URLError.self) { try resume.applied(storeID: "desktop", sequence: 41, snapshot: false) }
        #expect(resume.requiresRefresh(storeID: "replacement", snapshot: false, hasEvents: false))
    }

    @Test func pairingWaitsForDesktopGrant() async throws {
        let now: UInt64 = 1_800_000_000_000
        let pin = String(repeating: "A", count: 43)
        var controller = PairingController(bridge: ReferenceSaqrBridge())
        controller.scan("tamma://pair?v=1&host=host_vector_0000000001&hfp=\(pin)&nfp=\(pin)&inv=inv_0123456789abcdefghij&exp=\(now + 300000)&r=lan%3A192.168.1.20%3A7443", nowMs: now)
        let pending = try await MobileTransport.exchange(2, Data([17])) { frame in
            #expect(frame == Data([2, 17]))
            return Data([2, 23])
        }
        #expect(pending == Data([23]))
        controller.verified(code: "2SGQ")
        controller.hostApproved()
        guard case .comparing = controller.phase else { Issue.record("Premature approval"); return }
        controller.confirmMatch()
        await #expect(throws: SaqrError(code: "DEVICE.UNKNOWN", message: "DEVICE.UNKNOWN")) {
            _ = try await MobileTransport.exchange(3, Data([31])) { _ in Data([0xff]) + Data("DEVICE.UNKNOWN".utf8) }
        }
        guard case .awaitingHostApproval = controller.phase else { Issue.record("Lost pending state"); return }
        let grant = try await MobileTransport.exchange(3, Data([32])) { _ in Data([3, 42]) }
        #expect(grant == Data([42]))
        controller.hostApproved()
        #expect(controller.phase == .paired(hostId: "host_vector_0000000001"))
    }

    @Test func invalidOpcodeCannotAcknowledgeCommand() async {
        await #expect(throws: URLError.self) {
            _ = try await MobileTransport.exchange(4, Data()) { _ in Data([3]) }
        }
        #expect(MobileTransport.commandID().split(separator: "-")[2].first == "7")
    }
}
