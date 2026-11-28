import type { DaemonSnapshot, OrcItem, Project, SubThread } from "./types";

/** Deterministic demo projection so `pnpm dev` and tests look like real work. */
export function demoSnapshot(now = Date.now()): DaemonSnapshot {
  const t = (minutesAgo: number) => now - minutesAgo * 60_000;

  const projects: Project[] = [
    {
      id: "scratch",
      name: "Scratch",
      scratch: true,
      branch: null,
      pr: null,
      status: "idle",
      currentTask: "Quick project-less thread",
      activeSubThreads: 0,
      pendingDecisions: 0,
      completed: false,
    },
    {
      id: "tamma-desktop",
      name: "TammaDesktop",
      scratch: false,
      branch: "feat/d5-1-tauri2-svelte5-shell",
      pr: { number: 2, state: "open", checks: "pending", url: "https://github.com/Tam-ma/tamma-desktop/pulls" },
      status: "running",
      currentTask: "D5-1 · native shell & 4-zone layout",
      activeSubThreads: 3,
      pendingDecisions: 1,
      completed: false,
    },
    {
      id: "tamma-saas",
      name: "Tamma SaaS",
      scratch: false,
      branch: "main",
      pr: { number: 57, state: "open", checks: "failing", url: "https://github.com/Tam-ma/tamma/pulls" },
      status: "waiting_decision",
      currentTask: "Fix flaky retry in CI",
      activeSubThreads: 1,
      pendingDecisions: 2,
      completed: false,
    },
    {
      id: "lawh",
      name: "Lawh",
      scratch: false,
      branch: "main",
      pr: null,
      status: "idle",
      currentTask: "Decision server polish",
      activeSubThreads: 0,
      pendingDecisions: 0,
      completed: false,
    },
    {
      id: "tamma-cli-v1",
      name: "Tamma CLI v1",
      scratch: false,
      branch: "main",
      pr: { number: 41, state: "merged", checks: "passing", url: "https://github.com/Tam-ma/tamma/pulls" },
      status: "idle",
      currentTask: "Shipped",
      activeSubThreads: 0,
      pendingDecisions: 0,
      completed: true,
    },
  ];

  const desktopThread: OrcItem[] = [
    { kind: "divider", id: "div-1", taskId: "task-d2-5", label: "Task · D2-5 document contracts", at: t(240) },
    { kind: "message", id: "m-1", role: "user", author: "you", text: "Ship the versioned contracts package with golden fixtures.", at: t(239), streaming: false },
    { kind: "message", id: "m-2", role: "orc", author: "orc", text: "Decomposed into 4 tasks; @astra owns schemas, @kimi owns fixtures. PR #1 merged with all gates green.", at: t(200), streaming: false },
    { kind: "divider", id: "div-2", taskId: "task-d5-1", label: "Task · D5-1 native shell & 4-zone layout", at: t(60) },
    { kind: "message", id: "m-3", role: "user", author: "you", text: "Build the Tauri 2 + Svelte 5 shell with the locked 4-zone layout.", at: t(59), streaming: false },
    { kind: "message", id: "m-4", role: "orc", author: "orc", text: "Plan: Rust host (CSP, single-instance, tamma:// routing, tray), singleton IPC store with 16 ms batching, virtualized streams, then the four zones. Spawning @astra (Rust host), @kimi (stores) and @claude (layout).", at: t(58), streaming: false },
    {
      kind: "intervention",
      id: "iv-1",
      subThreadId: "st-astra",
      agent: "astra",
      userText: "Keep the deep-link parser closed-schema — reject unknown params instead of ignoring them.",
      agentReply: "Done: unknown/duplicate params now fail closed with DEEPLINK.UNKNOWN_PARAM; added tests.",
      at: t(30),
      silent: true,
      orcTokens: 0,
    },
    { kind: "decision", id: "dc-1", decisionId: "lawh-14", title: "Approve CSP: allow 'unsafe-inline' for style-src only?", severity: "normal", at: t(12) },
    { kind: "message", id: "m-5", role: "orc", author: "orc", text: "Waiting on your CSP decision in Lawh; layout work continues in parallel.", at: t(11), streaming: false },
  ];

  const saasThread: OrcItem[] = [
    { kind: "divider", id: "s-div-1", taskId: "task-57", label: "Task · issue #57 flaky retry", at: t(90) },
    { kind: "message", id: "s-m-1", role: "orc", author: "orc", text: "Review found 2 blocking issues in Retry.cs:88. Two fix paths proposed — decision needed.", at: t(20), streaming: false },
    { kind: "decision", id: "s-dc-1", decisionId: "lawh-15", title: "Pick fix path for flaky retry (force-push requires approval)", severity: "always_escalate", at: t(19) },
  ];

  const subThreads: SubThread[] = [
    {
      id: "st-astra",
      projectId: "tamma-desktop",
      agent: "astra",
      title: "Rust host: CSP, single-instance, deep links",
      status: "running",
      lines: [
        { id: "a-1", who: "tool", text: "cargo test — 31 passed", at: t(25) },
        { id: "a-2", who: "agent", text: "Wiring tray menu: Quit UI vs Stop daemon are separate items.", at: t(5) },
      ],
    },
    {
      id: "st-kimi",
      projectId: "tamma-desktop",
      agent: "kimi",
      title: "Singleton IPC store + batching",
      status: "waiting",
      lines: [{ id: "k-1", who: "agent", text: "Should bursts widen the flush window to 33 ms? Waiting on you.", at: t(8) }],
    },
    {
      id: "st-claude",
      projectId: "tamma-desktop",
      agent: "claude",
      title: "4-zone layout & dock",
      status: "running",
      lines: [{ id: "c-1", who: "agent", text: "Left nav collapses to 0 px; no residual rail.", at: t(3) }],
    },
    {
      id: "st-gemini",
      projectId: "tamma-desktop",
      agent: "gemini",
      title: "Icon set",
      status: "done",
      lines: [{ id: "g-1", who: "agent", text: "Generated icns/ico/png set.", at: t(40) }],
    },
    {
      id: "st-codex",
      projectId: "tamma-desktop",
      agent: "codex",
      title: "Workspace wiring",
      status: "done",
      lines: [{ id: "x-1", who: "agent", text: "Added apps/* to the pnpm workspace.", at: t(45) }],
    },
    {
      id: "st-saas-1",
      projectId: "tamma-saas",
      agent: "claude",
      title: "Reproduce flaky retry",
      status: "error",
      lines: [{ id: "sa-1", who: "tool", text: "dotnet test — 1 failed (timeout)", at: t(15) }],
    },
  ];

  return {
    projects,
    activeProjectId: "tamma-desktop",
    threads: { "tamma-desktop": desktopThread, "tamma-saas": saasThread, scratch: [], lawh: [], "tamma-cli-v1": [] },
    subThreads,
    quota: { provider: "Claude", account: "Max", sessionPct: 62, weeklyPct: 41, level: "ok" },
    autonomy: 75,
    decisions: [
      {
        id: "lawh-14",
        projectId: "tamma-desktop",
        title: "Approve CSP: allow 'unsafe-inline' for style-src only?",
        summary: "Svelte/paneforge set inline style attributes; scripts stay strict 'self'.",
        url: "https://lawh.example.invalid/d/lawh-14",
        status: "pending",
        at: t(12),
      },
      {
        id: "lawh-15",
        projectId: "tamma-saas",
        title: "Pick fix path for flaky retry",
        summary: "Option A rewrites the retry loop; option B adds jitter. Force-push needs approval.",
        url: "https://lawh.example.invalid/d/lawh-15",
        status: "pending",
        at: t(19),
      },
    ],
    preview: null,
    simulator: null,
  };
}
