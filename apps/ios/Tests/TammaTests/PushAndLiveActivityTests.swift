import Foundation
import Testing
@testable import TammaCore

@Suite("Content-free push")
struct WakeTests {
    let evaluator = WakeEvaluator(bridge: ReferenceSaqrBridge())
    let bridge = ReferenceSaqrBridge()

    @Test func acceptsExactlyOneOpaqueCode() throws {
        #expect(try bridge.validateWakePayload(#"{"wakeCode":"wk_0123456789"}"#).wakeCode == "wk_0123456789")
    }

    @Test(arguments: [
        (#"{"wakeCode":"wk_0123456789","title":"Deploy?"}"#, "PUSH.NOT_CONTENT_FREE"),
        (#"{"wakeCode":"wk_0123456789","wakeCode":"wk_9876543210"}"#, "PUSH.NOT_CONTENT_FREE"),
        (#"{"aps":{"alert":"hi"}}"#, "PUSH.MALFORMED"),
        (#"{"wakeCode":"short"}"#, "PUSH.MALFORMED"),
        (#"{"wakeCode":12345678}"#, "PUSH.MALFORMED"),
        (#"["wakeCode"]"#, "PUSH.MALFORMED"),
        ("not json", "PUSH.MALFORMED"),
    ])
    func refusesEverythingElse(raw: String, code: String) {
        #expect(throws: SaqrError.self) { try bridge.validateWakePayload(raw) }
        do { _ = try bridge.validateWakePayload(raw) } catch { #expect(error.code == code) }
    }

    @Test func apnsUserInfoToleratesOnlySilentAps() throws {
        #expect(try evaluator.validate(userInfo: ["aps": ["content-available": 1] as [String: any Sendable], "wakeCode": "wk_0123456789"]).wakeCode == "wk_0123456789")
        do {
            _ = try evaluator.validate(userInfo: ["aps": ["alert": "Merge PR 482?"] as [String: any Sendable], "wakeCode": "wk_0123456789"])
            Issue.record("alert accepted")
        } catch { #expect(error.code == "PUSH.NOT_CONTENT_FREE") }
        do {
            _ = try evaluator.validate(userInfo: ["wakeCode": "wk_0123456789", "body": "secret diff"])
            Issue.record("body accepted")
        } catch { #expect(error.code == "PUSH.NOT_CONTENT_FREE") }
    }

    @Test func wakeTriggersSyncThenLocalDerivation() async {
        let refused = await evaluator.handle(rawJSON: #"{"wakeCode":"wk_0123456789","title":"x"}"#, sync: { Issue.record("synced"); return true }, derive: { [] })
        #expect(refused == .refused(code: "PUSH.NOT_CONTENT_FREE"))
        let failed = await evaluator.handle(rawJSON: #"{"wakeCode":"wk_0123456789"}"#, sync: { false }, derive: { [] })
        #expect(failed == .syncFailed)
        let n = LocalNotification.derive(decisions: [decision("d1"), decision("d2", escalate: true)], quietHours: .off, now: t0)
        let ok = await evaluator.handle(rawJSON: #"{"wakeCode":"wk_0123456789"}"#, sync: { true }, derive: { n })
        #expect(ok == .rendered(notifications: n, badge: 2))
        #expect(n.first { $0.id == "decision:d2" }?.timeSensitive == true)
    }

    @Test func quietHoursSuppressAllButFloors() {
        let quiet = QuietHours(enabled: true, startMinute: 0, endMinute: 23 * 60 + 59)
        let n = LocalNotification.derive(decisions: [decision("d1"), decision("d2", escalate: true)], quietHours: quiet, now: t0, calendar: utc)
        #expect(n.map(\.id) == ["decision:d2"])
        #expect(n[0].timeSensitive == false)
    }
}

@Suite("Live Activities")
struct LiveActivityTests {
    let running = Workflow(id: "w1", title: "Auth", state: .running, stages: [WorkflowStage(id: "a", name: "Plan", status: .active)], providerChain: [], progressPercent: 10)

    @Test func updatesAreThrottledTo30sButEndsAreImmediate() {
        var p = LiveActivityProjector()
        let start = p.project(LiveActivityProjector.desired(workflows: [running], decisions: [], failovers: [:]), now: t0)
        #expect(start.count == 1)
        guard case .start = start[0] else { Issue.record("expected start"); return }

        var w = running
        w.stages[0].name = "Implement"
        #expect(p.project(LiveActivityProjector.desired(workflows: [w], decisions: [], failovers: [:]), now: t0.addingTimeInterval(5)).isEmpty)
        w.progressPercent = 40
        #expect(p.project(LiveActivityProjector.desired(workflows: [w], decisions: [], failovers: [:]), now: t0.addingTimeInterval(20)).isEmpty)
        let update = p.project(LiveActivityProjector.desired(workflows: [w], decisions: [], failovers: [:]), now: t0.addingTimeInterval(31))
        #expect(update.count == 1)
        if case .update(let c) = update[0] { #expect(c.progressPercent == 40 && c.detail == "Implement") } else { Issue.record("expected update") }

        w.state = .succeeded
        let end = p.project(LiveActivityProjector.desired(workflows: [w], decisions: [], failovers: [:]), now: t0.addingTimeInterval(32))
        #expect(end == [.end(activityId: "wf:w1")])
    }

    @Test func alwaysEscalateNeverOffersLockScreenAccept() {
        let desired = LiveActivityProjector.desired(workflows: [], decisions: [decision("d1"), decision("d2", escalate: true), decision("d3", required: 2)], failovers: [:])
        let actions = Dictionary(uniqueKeysWithValues: desired.map { ($0.activityId, $0.actions) })
        #expect(actions["dec:d1"] == [.accept, .revise, .open])
        #expect(actions["dec:d2"] == [.open])
        #expect(actions["dec:d3"] == [.open])
    }

    @MainActor
    @Test func presenterReceivesProjectedOperations() async {
        let store = CompanionStore(outbox: makeOutbox())
        store.workflows.upsert(running)
        store.inbox.apply(remote: decision("d9", escalate: true))
        let presenter = RecordingLiveActivityPresenter()
        await presenter.apply(store.projectLiveActivities())
        #expect(presenter.applied.count == 2)
        #expect(store.projectLiveActivities().isEmpty, "no change, no update")
    }
}
