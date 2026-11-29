import Testing
@testable import TammaCore

@Suite("Adaptive layout")
struct AdaptiveLayoutTests {
    @Test(arguments: [
        (LayoutContext(horizontal: .compact, width: 393, height: 852), LayoutMode.compactTabs),
        (LayoutContext(horizontal: .regular, width: 820, height: 1180), .twoColumn),
        (LayoutContext(horizontal: .regular, width: 1366, height: 1024), .threeColumn),
        (LayoutContext(horizontal: .regular, width: 1100, height: 1000), .twoColumn), // near-square foldable
        (LayoutContext(horizontal: .compact, width: 1200, height: 400), .compactTabs), // slide-over
    ])
    func modes(ctx: LayoutContext, expected: LayoutMode) {
        #expect(AdaptiveLayoutEngine.mode(for: ctx) == expected)
    }

    @MainActor
    @Test func compactToWidePreservesDraftCursorScrollAndDecision() throws {
        let store = CompanionStore(outbox: makeOutbox())
        store.threads.upsert(thread("t1", project: "p1"))
        store.inbox.apply(remote: decision("d1"))
        store.updateLayout(LayoutContext(horizontal: .compact, width: 393, height: 852))
        #expect(store.navigation.mode == .compactTabs)

        store.navigation.surface = .threads
        store.threads.selectedThreadId = "t1"
        store.threads.setDraft("t1", "half-written orc prompt")
        store.workflows.pageIndex = 2
        store.workflows.scrollAnchor = "a.swift#h9"
        store.inbox.selectedDecisionId = "d1"
        try store.inbox.respond("d1", verdict: .approve)

        for ctx in [
            LayoutContext(horizontal: .regular, width: 1366, height: 1024), // iPad landscape
            LayoutContext(horizontal: .regular, width: 1100, height: 1000), // foldable / Stage Manager
            LayoutContext(horizontal: .compact, width: 393, height: 852), // back to iPhone
        ] {
            store.updateLayout(ctx)
            #expect(store.navigation.surface == .threads)
            #expect(store.threads.selectedThreadId == "t1")
            #expect(store.threads.draft("t1") == "half-written orc prompt")
            #expect(store.workflows.pageIndex == 2)
            #expect(store.workflows.scrollAnchor == "a.swift#h9")
            #expect(store.inbox.selectedDecisionId == "d1")
            #expect(store.outbox.queue.pending(targetKey: "decision:d1").count == 1)
        }
        #expect(store.navigation.mode == .compactTabs)
    }
}
