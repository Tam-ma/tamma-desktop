import Foundation
import TammaCore

/// Demo content for previews, screenshots and the macOS dev build (no workstation needed).
@MainActor
public enum PreviewData {
    public static func store(now: Date = Date(), bridge: any SaqrBridge = ReferenceSaqrBridge()) -> CompanionStore {
        var routes = RouteManager()
        routes.configure(.lan, address: "192.168.1.20:7443")
        routes.configure(.relay, address: "wss://relay.example.invalid/v1")
        routes.report(.lan, healthy: true)
        let store = CompanionStore(bridge: bridge, outbox: CommandOutbox(routes: routes, clock: { now }))
        for d in [
            Decision(id: "d1", title: "Merge auth refactor", summary: "orc proposes merging PR 482 after green CI.", source: .taskView, projectId: "p1", revision: 3, createdAt: now),
            Decision(id: "d2", title: "Rotate production secrets", summary: "Always escalates: touches production credentials.", source: .lawh, projectId: "p1", revision: 1, alwaysEscalate: true, createdAt: now),
            Decision(id: "d3", title: "Adopt release checklist", summary: "Needs two of three maintainers.", source: .lawh, projectId: "p2", revision: 2, requiredApprovals: 2, approvals: ["maya"], createdAt: now),
        ] { store.inbox.apply(remote: d) }
        store.threads.upsert(OrcThread(
            id: "t1", projectId: "p1", projectName: "tamma-desktop",
            messages: [ThreadMessage(id: "m1", author: .orc, text: "CI is green on the auth refactor. Want me to open the PR?", at: now)],
            steerCards: [SteerCard(id: "s1", title: "Flaky test triage", summary: "Quarantined 2 flaky tests, filed follow-ups.", isSilent: true),
                         SteerCard(id: "s2", title: "Direct steer: prefer small PRs", summary: "Applied to all sub-threads.", isSilent: false, isDirectSteer: true)]
        ))
        store.workflows.upsert(Workflow(
            id: "w1", title: "Auth refactor", state: .running,
            stages: [WorkflowStage(id: "a", name: "Plan", status: .done), WorkflowStage(id: "b", name: "Implement", status: .active), WorkflowStage(id: "c", name: "Review", status: .pending)],
            providerChain: ["claude-opus-5-5", "claude-sonnet-5-5"], pullRequest: "#482", prStatus: .pending, ciStatus: .passing, progressPercent: 55
        ))
        store.workflows.setDiff(TurnDiff(workflowId: "w1", turnId: "turn-7", files: [
            DiffFile(path: "src/auth/session.ts", hunks: [DiffHunk(id: "h1", header: "@@ -10,6 +10,9 @@", lines: [" import { verify } from './jwt'", "-const TTL = 3600", "+const TTL = 900", "+export const REFRESH = true"])]),
        ]))
        store.quotas.accounts = [
            ProviderAccount(id: "a1", displayName: "Work", provider: "anthropic", limits: [
                AccountLimit(window: .fiveHour, used: 42, limit: 100, refillAtReset: 20),
                AccountLimit(window: .sevenDay, used: 300, limit: 1000),
                AccountLimit(window: .monthly, used: nil, limit: nil),
            ], recoveredAt: now.addingTimeInterval(-3600)),
            ProviderAccount(id: "a2", displayName: "Personal", provider: "anthropic", limits: [
                AccountLimit(window: .fiveHour, used: 10, limit: 50),
                AccountLimit(window: .sevenDay, used: nil, limit: nil),
                AccountLimit(window: .monthly, used: nil, limit: nil),
            ]),
        ]
        store.quotas.kpis = UsageKPIs(tokens: 1_284_000, requests: 912, costUSD: 41.7)
        store.quotas.modelBreakdown = [ModelUsage(model: "claude-opus-5-5", tokens: 840_000, costUSD: 31.2), ModelUsage(model: "claude-sonnet-5-5", tokens: 444_000, costUSD: 10.5)]
        store.quotas.costLines = [CostLine(bucket: .actual, amountUSD: 30), CostLine(bucket: .estimated, amountUSD: 8.2), CostLine(bucket: .imputed, amountUSD: 3.5)]
        return store
    }
}
