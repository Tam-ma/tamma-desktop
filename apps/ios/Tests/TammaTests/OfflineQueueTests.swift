import Foundation
import Testing
@testable import TammaCore

@Suite("Offline queue")
struct OfflineQueueTests {
    @Test func transitionTableMatchesTheProtocol() {
        let legal = QueueState.allCases.flatMap { a in QueueState.allCases.map { (a, $0) } }.filter { $0.0.canTransition(to: $0.1) }
        #expect(legal.map { "\($0.0.rawValue)>\($0.1.rawValue)" } == [
            "queued-local>sending", "queued-local>failed", "queued-local>superseded",
            "sending>queued-local", "sending>delivered", "sending>acked", "sending>failed",
            "delivered>acked", "delivered>failed", "failed>queued-local",
        ])
    }

    @Test func happyPathIdempotencyAndAcks() throws {
        var q = OfflineQueue()
        let a = try q.enqueue(commandId: "c1", kind: "orc.prompt", targetKey: "thread:t1", payload: "{}", supersede: .latestWins, now: t0)
        #expect(try q.enqueue(commandId: "c1", kind: "orc.prompt", targetKey: "thread:t1", payload: "{}", supersede: .latestWins, now: t0) == a)
        #expect(throws: QueueError.self) { try q.enqueue(commandId: "c1", kind: "orc.prompt", targetKey: "thread:t1", payload: "{\"x\":1}", supersede: .never, now: t0) }
        try q.markSending("c1", now: t0)
        try q.markDelivered("c1", now: t0)
        try q.markDelivered("c1", now: t0)
        try q.markAcked("c1", receiptId: "r1", now: t0)
        try q.markAcked("c1", receiptId: "r1", now: t0)
        #expect(throws: QueueError.self) { try q.markAcked("c1", receiptId: "r2", now: t0) }
        #expect(q.item("c1")?.history.map(\.state) == [.queuedLocal, .sending, .delivered, .acked])
        #expect(q.pending().isEmpty)
    }

    @Test func supersedingOnlyTouchesUnsentItems() throws {
        var q = OfflineQueue()
        try q.enqueue(commandId: "c1", kind: "orc.prompt", targetKey: "thread:t1", payload: "a", supersede: .latestWins, now: t0)
        try q.enqueue(commandId: "c2", kind: "orc.prompt", targetKey: "thread:t1", payload: "b", supersede: .latestWins, now: t0)
        #expect(q.item("c1")?.state == .superseded)
        #expect(q.item("c1")?.supersededBy == "c2")
        try q.markSending("c2", now: t0)
        try q.enqueue(commandId: "c3", kind: "orc.prompt", targetKey: "thread:t1", payload: "c", supersede: .latestWins, now: t0)
        #expect(q.item("c2")?.state == .sending)
        #expect(throws: QueueError.self) { try q.edit("c2", payload: "z", now: t0) }
        try q.edit("c3", payload: "d", now: t0)
        #expect(q.nextReady?.commandId == "c3")
    }

    @Test func expiryRetryAndCrashRestore() throws {
        var q = OfflineQueue(localTTL: 60)
        try q.enqueue(commandId: "c1", kind: "orc.prompt", targetKey: "t", payload: "a", supersede: .never, now: t0)
        try q.enqueue(commandId: "c2", kind: "orc.prompt", targetKey: "u", payload: "b", supersede: .never, now: t0.addingTimeInterval(30))
        let expired = q.expire(now: t0.addingTimeInterval(60))
        #expect(expired.map(\.commandId) == ["c1"])
        #expect(expired[0].failure == .expiredNotDelivered)
        #expect(throws: QueueError.self) { try q.retry("c1", now: t0) }

        try q.markSending("c2", now: t0)
        try q.markFailed("c2", failure: QueueFailure(code: .deliveryUnconfirmed, reason: "relay timeout", retryable: true), now: t0)
        try q.retry("c2", now: t0)
        try q.markSending("c2", now: t0)
        let restored = try OfflineQueue.restore(q.snapshot(), now: t0)
        #expect(restored.item("c2")?.state == .queuedLocal)
        #expect(restored.item("c2")?.attempts == 2)
        var r = restored
        let next = try r.enqueue(commandId: "c3", kind: "orc.prompt", targetKey: "v", payload: "c", supersede: .never, now: t0)
        #expect(next.order > restored.item("c2")!.order)
    }
}
