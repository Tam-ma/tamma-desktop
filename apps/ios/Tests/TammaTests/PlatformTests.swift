import CryptoKit
import Foundation
import Testing
@testable import TammaCore
@testable import TammaUI

@Suite("Quiet Studio tokens")
struct ThemeTests {
    @Test func canonicalHexValues() {
        #expect(QuietStudio.color(.canvas, .dark).hexString == "#0e0f11")
        #expect(QuietStudio.color(.surface, .dark).hexString == "#141518")
        #expect(QuietStudio.color(.canvas, .light).hexString == "#f3f3f5")
        #expect(QuietStudio.color(.surface, .light).hexString == "#ffffff")
        #expect(QuietStudio.color(.orcAccent, .dark).hexString == "#8f7ff7")
        #expect(QuietStudio.color(.directSteer, .light).hexString == "#3cc9b6")
        #expect(QuietStudio.minimumTapTarget >= 44)
    }

    @Test(arguments: TammaCore.ColorScheme.allCases)
    func textMeetsWCAGAAOnCanvasAndSurface(scheme: TammaCore.ColorScheme) {
        for bg in [TokenRole.canvas, .surface] {
            for fg in [TokenRole.textPrimary, .textSecondary, .textTertiary, .working, .input, .approval, .completed] {
                #expect(QuietStudio.color(fg, scheme).contrast(with: QuietStudio.color(bg, scheme)) >= 4.5, "\(fg) on \(bg) (\(scheme))")
            }
        }
    }
}

@Suite("Thread list status")
struct ThreadListStatusTests {
    @Test func anIdleThreadWithAFailureCodeStandsOutAsPaused() {
        var row = OrcThread(id: "t-1", projectId: "p", projectName: "p")
        row.workState = "idle"
        #expect(row.displayStatus.0 == "Idle")
        row.lastErrorCode = "PROVIDER.QUOTA.EXHAUSTED"
        #expect(row.displayStatus.0 == "Paused")
        #expect(row.displayStatus.1 == .input)
        row.workState = "working"
        #expect(row.displayStatus.0 == "In progress")
        row.workState = "failed"
        #expect(row.displayStatus.0 == "Needs attention")
    }
}

@Suite("Lawh Reading Room policy")
struct ReadingRoomTests {
    @Test func attributesAndRtl() {
        #expect(ReadingRoomPolicy.documentAttributes(mode: .decision, language: .arabic) == ["data-lawh-mode": "decision", "data-lawh-lang": "ar", "dir": "rtl"])
        let doc = ReadingRoomPolicy.document(body: "<p>x</p>", mode: .reading, language: .english)
        #expect(doc.contains(#"data-lawh-mode="reading""#))
        #expect(doc.contains(#"data-lawh-lang="en""#))
        #expect(doc.contains("default-src 'none'"))
    }

    @Test func navigationDecisions() {
        #expect(ReadingRoomPolicy.decide(url: URL(string: "about:blank"), isInitialLoad: true) == .allowInitialLoad)
        #expect(ReadingRoomPolicy.decide(url: URL(string: "https://docs.example.invalid/a"), isInitialLoad: false) == .confirmExternal(host: "docs.example.invalid"))
        #expect(ReadingRoomPolicy.decide(url: URL(string: "http://docs.example.invalid"), isInitialLoad: false) == .block)
        #expect(ReadingRoomPolicy.decide(url: URL(string: "javascript:alert(1)"), isInitialLoad: false) == .block)
        #expect(ReadingRoomPolicy.decide(url: URL(string: "file:///etc/hosts"), isInitialLoad: false) == .block)
        #expect(ReadingRoomPolicy.decide(url: URL(string: "https://user:pw@evil.example.invalid"), isInitialLoad: false) == .block)
        #expect(ReadingRoomPolicy.decide(url: URL(string: "about:blank"), isInitialLoad: false) == .block)
    }
}

@Suite("Widgets")
struct WidgetTests {
    @Test func inboxWidgetNeverListsFloorsAsRows() {
        let e = WidgetTimelinePlanner.inbox(now: t0, decisions: [decision("a"), decision("b", escalate: true)])[0]
        #expect(e.pendingCount == 2)
        #expect(e.escalations == 1)
        #expect(e.previewTitles == ["Decision a"])
        #expect(WidgetTimelinePlanner.nextRefresh(after: t0) == t0.addingTimeInterval(900))
    }

    @Test func quotaWidgetCarriesAllWindows() {
        let e = WidgetTimelinePlanner.quota(now: t0, accounts: [])[0]
        #expect(e.limits.map(\.window) == LimitWindow.allCases)
        #expect(e.limits.allSatisfy { $0.fill == .unknown })
    }
}

@Suite("Secure key storage")
struct KeyStoreTests {
    @Test func enclaveWrappingRoundTripsWithASoftwareP256Key() throws {
        let recipient = P256.KeyAgreement.PrivateKey() // the Secure Enclave key on device
        let material = Data(SaqrParityTests.seed("device-signing") + SaqrParityTests.seed("device-noise"))
        let wrapped = try EnclaveWrapper.seal(material, recipientPublic: recipient.publicKey, enclaveKey: Data("enclave-blob".utf8))
        #expect(!wrapped.sealed.contains(material.prefix(16)))
        #expect(try EnclaveWrapper.open(wrapped) { try recipient.sharedSecretFromKeyAgreement(with: $0) } == material)
        let other = P256.KeyAgreement.PrivateKey()
        #expect(throws: (any Error).self) { try EnclaveWrapper.open(wrapped) { try other.sharedSecretFromKeyAgreement(with: $0) } }
    }

    @Test func inMemoryStore() throws {
        let s = InMemoryKeyStore()
        try s.save(Data([1, 2]), label: "device")
        #expect(try s.load(label: "device") == Data([1, 2]))
        try s.remove(label: "device")
        #expect(try s.load(label: "device") == nil)
    }
}

@MainActor
@Suite("Preview composition")
struct PreviewTests {
    @Test func demoStoreExercisesAllFiveSurfaces() {
        let store = PreviewData.store(now: t0)
        #expect(store.inbox.pending.count == 3)
        #expect(store.threads.threads.count == 1)
        #expect(store.workflows.pages(for: "w1").count == 1)
        #expect(store.quotas.pooled(.monthly).fill == .unknown)
        #expect(store.settings.routeStatus == .connected(.lan))
        #expect(AppLanguage.arabic.isRightToLeft && !AppLanguage.english.isRightToLeft)
    }
}
