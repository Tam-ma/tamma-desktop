/**
 * Deterministic seed projections for demo mode and tests. All names are
 * fictional; nothing here is a real account, host or credential.
 */

import type { DiffHunk, Projections } from "../contracts/model";
import { HOUR_MS, MINUTE_MS } from "../core/time";

export const DEMO_HOST_ID = "host_demo_0123456789abcdef";
export const DEMO_DEVICE_ID = "device_phone_demo01";

export function demoProjections(now: number): Projections {
  return {
    decisions: [
      {
        id: "dec-review-r44",
        revision: 3,
        source: "task-view",
        projectId: "proj-retry",
        title: "Review r-44 — PR #12",
        subject: "Fix flaky retry in CI",
        whyLine: "dial 82: Review documents require human acceptance",
        dialAtEscalation: 82,
        createdAt: now - 12 * MINUTE_MS,
        severity: { blocking: 2, advisory: 1 },
        alwaysEscalate: null,
        options: [],
        workflowId: "wf-8f2",
        diffRef: { workflowId: "wf-8f2", turnId: "turn-7" },
        status: "pending",
        resolution: null,
      },
      {
        id: "dec-force-push",
        revision: 1,
        source: "task-view",
        projectId: "proj-retry",
        title: "Approve force-push to release/2.4",
        subject: "Rewrite 3 commits on an autonomous branch",
        whyLine: "always-escalate floor: force-push is never automated",
        dialAtEscalation: 82,
        createdAt: now - 4 * MINUTE_MS,
        severity: { blocking: 0, advisory: 0 },
        alwaysEscalate: { actionClass: "force-push" },
        options: [],
        workflowId: "wf-8f2",
        diffRef: null,
        status: "pending",
        resolution: null,
      },
      {
        id: "dec-lawh-naming",
        revision: 2,
        source: "lawh",
        projectId: "proj-notes",
        title: "Release notes tone",
        subject: "Lawh page: pick the release-notes voice",
        whyLine: "dial 82: product-voice decisions are yours",
        dialAtEscalation: 82,
        createdAt: now - 40 * MINUTE_MS,
        severity: { blocking: 0, advisory: 0 },
        alwaysEscalate: null,
        options: [
          { id: "opt-plain", label: "Plain and short" },
          { id: "opt-story", label: "Narrative" },
        ],
        workflowId: "wf-901",
        diffRef: null,
        status: "pending",
        resolution: null,
      },
    ],
    threads: [
      {
        id: "thread-retry",
        projectId: "proj-retry",
        projectName: "retry-service",
        activeTurnId: "turn-7",
        messages: [
          { id: "m1", role: "user", text: "Fix the flaky retry test before the release cut.", at: now - 2 * HOUR_MS, commandId: null },
          { id: "m2", role: "orc", text: "On it — wf-8f2 is in review. Two blocking findings need your call in the Inbox.", at: now - 15 * MINUTE_MS, commandId: null },
        ],
        subThreads: [
          { id: "sub-ci", title: "Bisect CI timeout", status: "silent", summary: "Narrowed to 3 commits", lastActivityAt: now - 5 * MINUTE_MS, question: null },
          { id: "sub-deps", title: "Bump retry library", status: "needs-intervention", summary: "Major version available", lastActivityAt: now - 8 * MINUTE_MS, question: "Take v5 (breaking API) or stay on v4.9?" },
          { id: "sub-lint", title: "Lint autofix", status: "settled", summary: "Applied 4 fixes", lastActivityAt: now - HOUR_MS, question: null },
        ],
      },
      {
        id: "thread-notes",
        projectId: "proj-notes",
        projectName: "release-notes",
        activeTurnId: null,
        messages: [{ id: "n1", role: "orc", text: "Draft ready; waiting on the tone decision.", at: now - 30 * MINUTE_MS, commandId: null }],
        subThreads: [],
      },
    ],
    workflows: [
      {
        id: "wf-8f2",
        title: "Fix flaky retry in CI",
        projectId: "proj-retry",
        state: "running",
        phase: "review",
        progressPercent: 56,
        stages: [
          { id: "s1", name: "decompose", status: "done" },
          { id: "s2", name: "implement", status: "done" },
          { id: "s3", name: "review", status: "active" },
          { id: "s4", name: "publish", status: "pending" },
        ],
        providerChain: ["claude_work", "kimi_k3.1_pro"],
        failovers: 1,
        pr: { number: 12, checks: [{ name: "unit", status: "pass" }, { name: "lint", status: "pass" }, { name: "e2e", status: "pending" }] },
        turnIds: ["turn-6", "turn-7"],
        updatedAt: now - 2 * MINUTE_MS,
      },
      {
        id: "wf-901",
        title: "Draft release notes",
        projectId: "proj-notes",
        state: "suspended",
        phase: "waiting on decision",
        progressPercent: null,
        stages: [
          { id: "s1", name: "draft", status: "done" },
          { id: "s2", name: "tone", status: "active" },
        ],
        providerChain: ["codex_pro"],
        failovers: 0,
        pr: null,
        turnIds: ["turn-2"],
        updatedAt: now - 30 * MINUTE_MS,
      },
    ],
    diffs: [
      {
        workflowId: "wf-8f2",
        turnId: "turn-7",
        turnLabel: "Turn 7 · review fixes",
        files: [
          { fileId: "f-retry", path: "src/Retry.cs", additions: 24, deletions: 8, language: "csharp" },
          { fileId: "f-tests", path: "tests/RetryTests.cs", additions: 61, deletions: 0, language: "csharp" },
          { fileId: "f-ci", path: ".github/workflows/ci.yml", additions: 6, deletions: 2, language: "yaml" },
        ],
      },
    ],
    accounts: [
      {
        id: "acct-claude-work",
        displayName: "claude_work",
        driver: "claude",
        accent: 1,
        state: "exhausted",
        inUseBy: null,
        chainPosition: 0,
        windows: [
          { tier: "5h", usedPercent: 100, resetsAt: now + 2 * HOUR_MS, provenance: "upstream_probe" },
          { tier: "weekly", usedPercent: 71, resetsAt: now + 3 * 24 * HOUR_MS, provenance: "upstream_probe" },
          { tier: "monthly", usedPercent: null, resetsAt: null, provenance: null },
        ],
        recoveredAt: null,
      },
      {
        id: "acct-kimi",
        displayName: "kimi_k3.1_pro",
        driver: "kimi",
        accent: 3,
        state: "in-use",
        inUseBy: "wf-8f2",
        chainPosition: 1,
        windows: [
          { tier: "5h", usedPercent: 22, resetsAt: now + 4 * HOUR_MS, provenance: "passive_telemetry" },
          { tier: "weekly", usedPercent: 48, resetsAt: now + 5 * 24 * HOUR_MS, provenance: "passive_telemetry" },
          { tier: "monthly", usedPercent: 91, resetsAt: now + 9 * 24 * HOUR_MS, provenance: "local_plan_limit" },
        ],
        recoveredAt: null,
      },
      {
        id: "acct-codex",
        displayName: "codex_pro",
        driver: "codex",
        accent: 2,
        state: "active",
        inUseBy: null,
        chainPosition: 2,
        windows: [
          { tier: "5h", usedPercent: 12, resetsAt: now + HOUR_MS, provenance: "upstream_probe" },
          { tier: "weekly", usedPercent: 9, resetsAt: now + 6 * 24 * HOUR_MS, provenance: "upstream_probe" },
        ],
        recoveredAt: now - 20 * MINUTE_MS,
      },
    ],
    failovers: [
      {
        id: "fo-1",
        fromAccountId: "acct-claude-work",
        toAccountId: "acct-kimi",
        reason: "quota-exhausted",
        at: now - 50 * MINUTE_MS,
        status: "completed",
        handoffId: "hs_9c1",
        workflowId: "wf-8f2",
        resetsAt: now + 2 * HOUR_MS,
      },
    ],
    budget: { period: "week", capCents: 2000, spendCents: { actual: 810, estimated: 330, imputed: 100 } },
    devices: [
      { id: DEMO_DEVICE_ID, label: "Pocket phone", fingerprintPrefix: "4K72·9QX1", lastSeenAt: now, transport: "lan", isThisDevice: true, status: "active" },
      { id: "device_tablet_demo02", label: "Old tablet", fingerprintPrefix: "Z3M8·2HTW", lastSeenAt: now - 3 * 24 * HOUR_MS, transport: "relay", isThisDevice: false, status: "active" },
    ],
    autonomy: {
      value: 82,
      ticks: [
        { actionClass: "review-accept", label: "reviews", allowedFrom: 85 },
        { actionClass: "deploy-staging", label: "staging deploys", allowedFrom: 95 },
        { actionClass: "force-push", label: "force-push", allowedFrom: 101 },
      ],
    },
  };
}

export function demoHunks(fileId: string): readonly DiffHunk[] {
  const hunk = (start: number, adds: number): DiffHunk => ({
    header: `@@ -${start},4 +${start},${4 + adds} @@`,
    lines: [
      { kind: "ctx", oldNo: start, newNo: start, text: "    public async Task<T> ExecuteAsync<T>(Func<Task<T>> op)" },
      { kind: "del", oldNo: start + 1, newNo: null, text: "        for (var i = 0; i < 3; i++)" },
      ...Array.from({ length: adds }, (_, i) => ({ kind: "add" as const, oldNo: null, newNo: start + 1 + i, text: `        // ${fileId} change ${i + 1}` })),
      { kind: "ctx", oldNo: start + 2, newNo: start + 1 + adds, text: "        {" },
    ],
  });
  return [hunk(10, 3), hunk(40, 2), hunk(90, 4)];
}
