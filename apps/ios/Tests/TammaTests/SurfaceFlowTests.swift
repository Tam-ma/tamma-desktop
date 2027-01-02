import Foundation
import Testing
@testable import TammaCore

@MainActor
@Suite("Inbox")
struct InboxFlowTests {
    @Test func alwaysEscalateFloorRequiresAcknowledgement() throws {
        let outbox = makeOutbox()
        let inbox = InboxModel(outbox: outbox, decisions: [decision("d1", escalate: true)])
        #expect(throws: InboxModel.InboxError.floorNotAcknowledged) { try inbox.respond("d1", verdict: .approve) }
        inbox.acknowledgeFloor("d1")
        let item = try inbox.respond("d1", verdict: .approve)
        #expect(item.kind == "decision.respond")
        #expect(item.expectedRevision == 1)
        #expect(item.payload.contains("\"expectedRevision\":1"))
        // No optimistic outcome: still pending until the host decides.
        #expect(inbox.decision("d1")?.isPending == true)
    }

    @Test func bulkApproveSkipsFloorsAndVotes() {
        let inbox = InboxModel(outbox: makeOutbox(), decisions: [
            decision("ok1"), decision("floor", escalate: true), decision("vote", required: 2), decision("ok2"),
        ])
        let r = inbox.bulkApprove(["ok1", "floor", "vote", "ok2", "missing"])
        #expect(r.approved == ["ok1", "ok2"])
        #expect(r.skipped == ["floor": .alwaysEscalate, "vote": .multiDecider, "missing": .notPending])
    }

    @Test func multiDeciderProgress() {
        let inbox = InboxModel(outbox: makeOutbox(), decisions: [decision("v", required: 3, approvals: ["a", "b", "a"])])
        #expect(inbox.agreement("v") == (2, 3))
    }

    @Test func casConflictFailsQueuedVerdictAndExplains() throws {
        let outbox = makeOutbox()
        let inbox = InboxModel(outbox: outbox, decisions: [decision("d1", revision: 4)])
        let item = try inbox.respond("d1", verdict: .reject)
        var decided = decision("d1", revision: 5)
        decided.outcome = DecisionOutcome(verdict: .approve, decidedBy: "desktop", decidedAt: Date(timeIntervalSince1970: 1_800_000_000 + 3_900))
        inbox.apply(remote: decided)
        let failed = try #require(outbox.queue.item(item.commandId))
        #expect(failed.state == .failed)
        #expect(failed.failure?.code == .conflict)
        #expect(failed.failure?.conflictBy == "desktop")
        #expect(inbox.conflict?.message(calendar: utc) == "Already decided by desktop at 09:05")
        // Stale rows never move backwards.
        inbox.apply(remote: decision("d1", revision: 3))
        #expect(inbox.decision("d1")?.revision == 5)
    }

    @Test func computerOnlyApprovalsBlockApproveAndAllowDeclineOrChange() throws {
        var deps = decision("d-deps")
        deps.computerOnlyKind = .packageInstall
        var cmd = decision("d-cmd")
        cmd.computerOnlyKind = .changedCommand
        let outbox = makeOutbox()
        let inbox = InboxModel(outbox: outbox, decisions: [deps, cmd])
        #expect(throws: InboxModel.InboxError.computerOnlyApproval) { try inbox.respond("d-deps", verdict: .approve) }
        #expect(throws: InboxModel.InboxError.computerOnlyApproval) { try inbox.respond("d-cmd", verdict: .approve) }
        let bulk = inbox.bulkApprove(["d-deps", "d-cmd"])
        #expect(bulk.approved.isEmpty)
        #expect(bulk.skipped == ["d-deps": .computerOnly, "d-cmd": .computerOnly])
        let decline = try inbox.respond("d-deps", verdict: .reject)
        #expect(decline.payload.contains("\"verdict\":\"reject\""))
        let change = try inbox.respond("d-cmd", verdict: .revise, feedback: "Keep the original test script")
        #expect(change.payload.contains("\"verdict\":\"revise\""))
        #expect(LiveActivityProjector.lockScreenActions(for: deps) == [.open])
        #expect(LiveActivityProjector.lockScreenActions(for: cmd) == [.open])
    }
}

@MainActor
@Suite("Threads")
struct ThreadsFlowTests {
    @Test func oneResidentThreadPerProjectAndSilentCardsCollapse() {
        let m = ThreadsModel(outbox: makeOutbox(), threads: [thread("t1", project: "p1")])
        #expect(m.threads[0].steerCards[0].isExpanded == false)
        m.toggleSteerCard(threadId: "t1", cardId: "s1")
        m.upsert(thread("t1-new", project: "p1"))
        #expect(m.threads.count == 1)
        #expect(m.residentThread(projectId: "p1")?.id == "t1-new")
        #expect(m.threads[0].steerCards[0].isExpanded == true, "expansion survives a refresh")
    }

    @Test func promptsAreLatestWinsAndClearTheDraft() throws {
        let outbox = makeOutbox(live: false)
        let m = ThreadsModel(outbox: outbox, threads: [thread("t1", project: "p1")])
        #expect(throws: ThreadsModel.ThreadsError.emptyPrompt) { try m.send(threadId: "t1") }
        m.setDraft("t1", "first")
        let a = try m.send(threadId: "t1")
        #expect(m.draft("t1").isEmpty)
        m.setDraft("t1", "second")
        _ = try m.send(threadId: "t1")
        #expect(outbox.queue.item(a.commandId)?.state == .superseded)
        #expect(outbox.queue.pending(targetKey: "thread:t1").count == 1)
    }

    @Test func voiceDictationIsEditableAndNeverAutoSent() {
        let outbox = makeOutbox()
        let m = ThreadsModel(outbox: outbox, threads: [thread("t1", project: "p1")])
        m.setDraft("t1", "Please")
        m.startListening()
        m.finishDictation("ship the fix", into: "t1")
        #expect(m.voice == .review("Please ship the fix"))
        #expect(m.draft("t1") == "Please ship the fix")
        #expect(outbox.queue.items.isEmpty)
    }

    @Test func autonomyDialHasNoOptimisticUpdate() throws {
        let m = ThreadsModel(outbox: makeOutbox(), autonomy: AutonomyDial(confirmed: 85))
        try m.requestAutonomy(120)
        #expect(m.autonomy.confirmed == 85)
        #expect(m.autonomy.requested == 100)
        #expect(m.autonomy.isPending)
        m.applyPolicyChanged(95)
        #expect(m.autonomy.confirmed == 95)
        #expect(!m.autonomy.isPending)
        #expect(AutonomyDial.clamp(-5) == 0)
        #expect(AutonomyDial.clamp(0) == 0)

        let offline = ThreadsModel(outbox: makeOutbox(live: false))
        #expect(throws: SaqrError.self) { try offline.requestAutonomy(90) }
    }

    @Test func decodesSystemNoticeMessagesFromThreadReadFixture() throws {
        #expect(ThreadMessage.author(senderKind: "system", mode: "notice") == .system)
        #expect(ThreadMessage.author(senderKind: nil, mode: "notice") == .system)
        #expect(ThreadMessage.author(senderKind: "user", mode: "queue") == .user)
        #expect(ThreadMessage.author(senderKind: "agent", mode: "queue") == .orc)

        // Pin against the shared daemon `thread.read` fixture so system notices stay `.system`.
        let fixtureURL = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // TammaTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // ios
            .deletingLastPathComponent() // apps
            .appendingPathComponent("android/core/domain/src/test/resources/fixtures/saqr/thread_read_reply.json")
        let data = try Data(contentsOf: fixtureURL)
        let root = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let rows = try #require(root["messages"] as? [[String: Any]])
        let authors = rows.map {
            ThreadMessage.author(
                senderKind: $0["sender_kind"] as? String,
                mode: $0["mode"] as? String)
        }
        #expect(authors == [.user, .system])
    }
}

@MainActor
@Suite("Workflows & diffs")
struct WorkflowFlowTests {
    func diff(hunkBytes: Int, count: Int) -> TurnDiff {
        let line = "+" + String(repeating: "x", count: 99)
        let lines = Array(repeating: line, count: hunkBytes / 101)
        return TurnDiff(workflowId: "w1", turnId: "t", files: [
            DiffFile(path: "a.swift", hunks: (0..<count).map { DiffHunk(id: "h\($0)", header: "@@", lines: lines) }),
        ])
    }

    @Test func pagesStayWithin256KiB() {
        let pages = DiffPager.pages(diff(hunkBytes: 100_000, count: 7))
        #expect(pages.count == 4)
        #expect(pages.allSatisfy { $0.byteCount <= DiffPager.maxPageBytes })
        #expect(pages.flatMap(\.entries).count == 7)
        let s = DiffPager.summary(diff(hunkBytes: 1_010, count: 2))
        #expect(s.files == 1 && s.additions == 20 && s.deletions == 0)
    }

    @Test func oversizedHunkIsTruncatedNotShippedWhole() {
        let pages = DiffPager.pages(diff(hunkBytes: 600_000, count: 1))
        #expect(pages.count == 1)
        #expect(pages[0].entries[0].truncated)
        #expect(pages[0].byteCount <= DiffPager.maxPageBytes)
    }

    @Test func stopIsLiveOnlyAndConfirmed() throws {
        let running = Workflow(id: "w1", title: "W", state: .running, stages: [], providerChain: ["a", "b"])
        let done = Workflow(id: "w2", title: "D", state: .succeeded, stages: [], providerChain: [])
        let outbox = makeOutbox()
        let m = WorkflowsModel(outbox: outbox, workflows: [running, done])
        #expect(throws: WorkflowsModel.WorkflowsError.notLive) { try m.requestStop("w2") }
        try m.requestStop("w1")
        #expect(m.stopConfirmation == "w1")
        m.cancelStop()
        #expect(try m.confirmStop() == nil, "nothing is sent without confirmation")
        try m.requestStop("w1")
        #expect(try m.confirmStop() != nil)
        #expect(outbox.liveLog.map(\.method) == ["orc.stop"])
        #expect(outbox.queue.items.isEmpty, "Stop is never queued")

        let offline = WorkflowsModel(outbox: makeOutbox(live: false), workflows: [running])
        #expect(throws: SaqrError.self) { try offline.requestStop("w1") }
    }
}

@MainActor
@Suite("Quotas & cost")
struct QuotaFlowTests {
    @Test func pooledLimitsUnknownIsNeverZero() {
        let accounts = [
            ProviderAccount(id: "a", displayName: "A", provider: "x", limits: [AccountLimit(window: .fiveHour, used: 30, limit: 100, refillAtReset: 10), AccountLimit(window: .monthly, used: nil, limit: nil)]),
            ProviderAccount(id: "b", displayName: "B", provider: "x", limits: [AccountLimit(window: .fiveHour, used: 20, limit: 100), AccountLimit(window: .monthly, used: nil, limit: nil)]),
            ProviderAccount(id: "c", displayName: "C", provider: "x", limits: [AccountLimit(window: .fiveHour, used: nil, limit: nil)]),
        ]
        let five = QuotasModel.pooled(.fiveHour, accounts: accounts)
        #expect(five.fill == .known(0.25))
        #expect(five.refillPreview == 0.05)
        #expect(five.isPartial)
        let monthly = QuotasModel.pooled(.monthly, accounts: accounts)
        #expect(monthly.fill == .unknown)
        #expect(monthly.fill.fraction == nil, "unknown is not 0%")
        #expect(QuotasModel.pooled(.sevenDay, accounts: []).fill == .unknown)
    }

    @Test func recoveredBadgeAndThreeCostBuckets() {
        let m = QuotasModel(
            accounts: [
                ProviderAccount(id: "a", displayName: "A", provider: "x", limits: [], recoveredAt: t0.addingTimeInterval(-3_600)),
                ProviderAccount(id: "b", displayName: "B", provider: "x", limits: [], recoveredAt: t0.addingTimeInterval(-86_400)),
            ],
            costLines: [CostLine(bucket: .actual, amountUSD: 10), CostLine(bucket: .imputed, amountUSD: 2.5), CostLine(bucket: .actual, amountUSD: 5)]
        )
        #expect(m.recoveredAccounts(now: t0).map(\.id) == ["a"])
        #expect(QuotasModel.recoveredBadgeCode == "PROVIDER.QUOTA.RECOVERED")
        #expect(m.costBreakdown.map(\.bucket) == [.actual, .estimated, .imputed])
        #expect(m.costBreakdown.map(\.amountUSD) == [15, 0, 2.5])
        #expect(m.totalCostUSD == 17.5)
    }
}

@MainActor
@Suite("Settings & pairing")
struct SettingsFlowTests {
    @Test func typedNameRevocation() throws {
        let s = SettingsModel(outbox: makeOutbox(), bridge: ReferenceSaqrBridge(), devices: [
            PairedDevice(id: "dev1", name: "Maya's iPad", platform: "ios", pairedAt: t0),
        ])
        #expect(throws: SettingsModel.SettingsError.nameMismatch) { try s.revoke(deviceId: "dev1", typedName: "maya's ipad") }
        try s.revoke(deviceId: "dev1", typedName: "  Maya's iPad ")
        #expect(s.devices.isEmpty)
    }

    @Test func defaultsQuietHoursAndPrivacy() {
        let s = SettingsModel(outbox: makeOutbox(), bridge: ReferenceSaqrBridge())
        #expect(s.speech == .onDeviceApple)
        let q = QuietHours(enabled: true, startMinute: 22 * 60, endMinute: 7 * 60)
        func at(_ h: Int, _ m: Int) -> Date { utc.date(bySettingHour: h, minute: m, second: 0, of: t0)! }
        #expect(q.contains(at(23, 0), calendar: utc))
        #expect(q.contains(at(6, 59), calendar: utc))
        #expect(!q.contains(at(7, 0), calendar: utc))
        #expect(!QuietHours.off.contains(at(23, 0), calendar: utc))
        #expect(s.privacyNeedsAcknowledgement)
        s.acknowledgePrivacy()
        #expect(!s.privacyNeedsAcknowledgement)
        #expect(RelayPrivacyStatement.current.points.contains { $0.contains("no terminal") })
    }

    @Test func pairingFlowWithSasComparison() throws {
        let bridge = ReferenceSaqrBridge()
        var p = PairingController(bridge: bridge)
        let nowMs: UInt64 = 1_800_000_000_000
        let uri = "tamma://pair?v=1&host=host_vector_0000000001&hfp=\(String(repeating: "A", count: 43))&nfp=\(String(repeating: "B", count: 43))&inv=inv_0123456789abcdefghij&exp=\(nowMs + 300_000)&r=lan%3A192.168.1.20%3A7443%2Crelay%3Awss%3A%2F%2Frelay.example.invalid"
        p.scan(uri, nowMs: nowMs)
        guard case .scanned(let invite) = p.phase else { Issue.record("not scanned: \(p.phase)"); return }
        #expect(invite.routes.map(\.kind) == [.lan, .relay])
        p.bundleVerified(transcript: SasTranscript(hostSigningFingerprint: invite.hostSigningFingerprint, hostNoiseFingerprint: invite.hostNoiseFingerprint, deviceJkt: "j", deviceNoiseFingerprint: "n", invitation: invite.invitation, nonce: "x"))
        guard case .comparing(_, let sas) = p.phase else { Issue.record("not comparing"); return }
        #expect(sas.count == 4)
        p.confirmMatch(typed: sas.lowercased())
        p.hostApproved()
        #expect(p.phase == .paired(hostId: "host_vector_0000000001"))

        var expired = PairingController(bridge: bridge)
        expired.scan(uri, nowMs: nowMs + 300_000)
        #expect(expired.phase == .failed(code: "PAIRING.INVITATION_EXPIRED", message: "the pairing code expired"))
        #expect(PairingController.spoken("2SGQ") == "2 S G Q")
    }
}

@Suite("Review requests")
@MainActor
struct ReviewRequestTests {
    @Test func revisionIncludesFeedbackAndDisplayedRevision() throws {
        let inbox = InboxModel(outbox: makeOutbox(), decisions: [decision("review", revision: 4)])
        #expect(throws: SaqrError.self) { try inbox.respond("review", verdict: .revise) }
        let item = try inbox.respond("review", verdict: .revise, feedback: "Check the second hunk.")
        let payload = try JSONSerialization.jsonObject(with: Data(item.payload.utf8)) as? [String: Any]
        #expect(payload?["feedback"] as? String == "Check the second hunk.")
        #expect(payload?["expectedRevision"] as? Int == 4)
    }
}

@Suite("Companion display")
struct CompanionDisplayTests {
    @Test func threadFailuresShowGuidanceAndOnlySafeDiagnosticCodes() {
        let missing = CompanionIssue.threadFailure(code: nil, reason: "no provider chain matches this project/role/task; configure one with provider.routing.chain.set")
        #expect(missing.messageKey.contains("Settings → Providers"))
        let unknown = CompanionIssue.threadFailure(code: nil, reason: "FUTURE.NEW_ERROR: diagnostic with a private file path")
        #expect(unknown.code == "FUTURE.NEW_ERROR")
        #expect(CompanionIssue(code: "-32004").code == "-32004")
        #expect(CompanionIssue(code: "E712").code == "E712")
        #expect(!unknown.messageKey.contains("private"))
        #expect(CompanionIssue.threadFailure(code: nil, reason: "private detail only").code == "THREAD.FAILED")
        #expect(CompanionIssue(code: "method.name with arbitrary text").code == "APP.UNKNOWN")
        #expect(CompanionIssue(SaqrError(code: "PAIRING.INVITATION_EXPIRED", message: "private")).messageKey.contains("new code"))
    }

    /// The closed codes the desktop stores as `last_error_code` (tamma-threads `FailureCode`).
    static let threadFailureCodes = [
        "PROVIDER.NOT_CONFIGURED", "ROLES.NEEDS_RANKING", "PROVIDER_FAILOVER.CHAIN.EXHAUSTED",
        "PROVIDER.ACCOUNT.SIGNED_OUT", "PROVIDER.QUOTA.EXHAUSTED", "PROVIDER.CONTEXT_TOO_SMALL",
        "PROVIDER.WEAKER_MODEL_ONLY", "PROVIDER.SWITCH_APPROVAL_REQUIRED", "PROVIDER.UNAVAILABLE",
        "THREAD.TURN_BUDGET_EXHAUSTED", "THREAD.REVIEW_REJECTED", "THREAD.RECONCILE_REQUIRED",
        "THREAD.WORKSPACE_UNAVAILABLE", "DISK.FULL", "THREAD.RESUME_BLOCKED", "THREAD.TUTORIAL_PENDING",
        "THREAD.SUSPENDED", "THREAD.FAILED",
    ]

    @Test func everyThreadFailureCodeHasItsOwnTranslatedGuidance() throws {
        let fallback = CompanionIssue(code: "THREAD.FAILED").messageKey
        let resources = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Sources/TammaUI/Resources")
        let tables = try ["en", "ar"].map {
            try String(contentsOf: resources.appendingPathComponent("\($0).lproj/Localizable.strings"), encoding: .utf8)
        }
        for code in Self.threadFailureCodes {
            let issue = CompanionIssue.threadFailure(code: code, reason: "auth failed in /example/home/repo/src/lib.rs")
            #expect(issue.code == code)
            #expect(!issue.messageKey.contains("/example"), "\(code)")
            if code != "THREAD.FAILED" {
                #expect(issue.messageKey != fallback, "\(code) falls back to the generic text")
            }
            for table in tables {
                #expect(table.contains("\"\(issue.messageKey)\" = "), "\(code) is not translated")
            }
        }
    }

    @Test func aThreadFailureCodeWinsOverTheProseAndBadCodesFallBack() {
        let quota = CompanionIssue.threadFailure(code: "PROVIDER.QUOTA.EXHAUSTED", reason: "suspended: all_candidates_unavailable")
        #expect(quota.messageKey.contains("usage limit"))
        let rejected = CompanionIssue.threadFailure(code: "THREAD.REVIEW_REJECTED", reason: "rejected by reviewer")
        #expect(rejected.messageKey.contains("rejected in review"))
        // A code that is not a diagnostic code is ignored: the prose fallback decides, and
        // never shows the text itself.
        let bad = CompanionIssue.threadFailure(code: "auth failed for /example/home", reason: "private detail")
        #expect(bad.code == "THREAD.FAILED")
        #expect(!bad.messageKey.contains("private"))
    }

    @Test func anIdleThreadPausedWithACodeShowsItsGuidance() {
        let suspensions = [
            "PROVIDER_FAILOVER.CHAIN.EXHAUSTED", "PROVIDER.ACCOUNT.SIGNED_OUT", "PROVIDER.QUOTA.EXHAUSTED",
            "PROVIDER.CONTEXT_TOO_SMALL", "PROVIDER.WEAKER_MODEL_ONLY", "PROVIDER.SWITCH_APPROVAL_REQUIRED",
            "PROVIDER.UNAVAILABLE", "THREAD.SUSPENDED", "THREAD.RESUME_BLOCKED", "THREAD.TUTORIAL_PENDING",
        ]
        for code in suspensions {
            let issue = CompanionIssue.threadIssue(workState: "idle", code: code, reason: "suspended: all_candidates_unavailable")
            #expect(issue?.code == code)
            #expect(issue?.messageKey == CompanionIssue(code: code).messageKey)
        }
        let quota = CompanionIssue.threadIssue(workState: "idle", code: "PROVIDER.QUOTA.EXHAUSTED", reason: nil)
        #expect(quota?.messageKey.contains("usage limit") == true)
        // An idle thread with no code (or a bad one) is just idle; a working thread's code is
        // stale; a failed thread always says something.
        #expect(CompanionIssue.threadIssue(workState: "idle", code: nil, reason: "waiting: private") == nil)
        #expect(CompanionIssue.threadIssue(workState: "idle", code: "", reason: nil) == nil)
        #expect(CompanionIssue.threadIssue(workState: "idle", code: "free text /example/home", reason: nil) == nil)
        #expect(CompanionIssue.threadIssue(workState: "working", code: "PROVIDER.QUOTA.EXHAUSTED", reason: nil) == nil)
        #expect(CompanionIssue.threadIssue(workState: "failed", code: nil, reason: "private detail")?.code == "THREAD.FAILED")
    }

    @MainActor @Test func machineNameAcceptsOnlyNames() {
        let settings = SettingsModel(outbox: makeOutbox(), bridge: ReferenceSaqrBridge())
        settings.machine = "opaque-id"
        for candidate in ["127.0.0.1", "127.0.0.1.", "127.1", "[::1]", "fe80::2%en0", "ws://192.168.1.1:8123", "opaque-id", "", "localhost"] {
            settings.setComputerName(candidate)
            #expect(settings.computerName == nil)
        }
        settings.setComputerName("  Mahmoud’s Mac Studio  ")
        #expect(settings.computerName == "Mahmoud’s Mac Studio")
        settings.setComputerName(nil)
        #expect(settings.computerName == nil)
    }
}
