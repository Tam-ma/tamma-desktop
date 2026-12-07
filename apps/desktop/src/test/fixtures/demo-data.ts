import { DEFAULT_CONFIG } from "../../lib/config/studio";
import { demoCheckpoints, demoContext, demoUsageHistory } from "./demo-history";
import type { DaemonSnapshot, DiffFile, DiffLine, Milestone, ModelTier, OrcItem, Project, ProviderAccount, SubThread, TaskItem } from "../../lib/ipc/types";

/** Build diff rows from a compact unified-diff body (stable ids for keyed rows). */
function diffFile(path: string, status: DiffFile["status"], body: string): DiffFile {
  const lines: DiffLine[] = [];
  let oldNo = 0;
  let newNo = 0;
  let additions = 0;
  let deletions = 0;
  body.split("\n").forEach((raw, i) => {
    const id = `${path}:${i}`;
    if (raw.startsWith("@@")) {
      const m = /-(\d+)(?:,\d+)? \+(\d+)/.exec(raw);
      oldNo = Number(m?.[1] ?? 1);
      newNo = Number(m?.[2] ?? 1);
      lines.push({ id, kind: "hunk", oldNo: null, newNo: null, text: raw });
    } else if (raw.startsWith("+")) {
      additions += 1;
      lines.push({ id, kind: "add", oldNo: null, newNo: newNo++, text: raw.slice(1) });
    } else if (raw.startsWith("-")) {
      deletions += 1;
      lines.push({ id, kind: "del", oldNo: oldNo++, newNo: null, text: raw.slice(1) });
    } else {
      lines.push({ id, kind: "ctx", oldNo: oldNo++, newNo: newNo++, text: raw.slice(1) });
    }
  });
  return { path, status, additions, deletions, lines };
}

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
      registered: true,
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
        { id: "a-2", who: "agent", text: "Adding Quit Tamma to the tray menu.", at: t(5) },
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

  const hour = 3_600_000;
  const accounts: ProviderAccount[] = [
    {
      id: "claude-max",
      provider: "Claude",
      account: "Max",
      plan: "Max 20×",
      status: "active",
      live: { pct: 62, resetsAt: now + 2.4 * hour, observedAt: now - 60_000 },
      passive: { pct: 41, resetsAt: now + 4 * 24 * hour, observedAt: now - 5 * 60_000 },
      planCap: { used: 1_230, cap: 2_000, unit: "messages / 5h" },
      models: ["anthropic/claude-opus", "anthropic/claude-sonnet"],
    },
    {
      id: "codex-pro",
      provider: "ChatGPT",
      account: "Pro",
      plan: "Pro",
      status: "standby",
      live: { pct: 28, resetsAt: now + 1.1 * hour, observedAt: now - 2 * 60_000 },
      passive: { pct: 33, resetsAt: now + 6 * 24 * hour, observedAt: now - 9 * 60_000 },
      planCap: { used: 310, cap: 1_500, unit: "tasks / 5h" },
      models: ["openai/gpt-5-codex"],
    },
    {
      id: "gemini-ultra",
      provider: "Gemini",
      account: "Ultra",
      plan: "AI Ultra",
      status: "cooldown",
      live: { pct: null, resetsAt: null, observedAt: null },
      passive: { pct: 71, resetsAt: now + 9 * hour, observedAt: now - 30 * 60_000 },
      planCap: null,
      models: ["google/gemini-pro"],
    },
    {
      id: "kimi-team",
      provider: "Kimi",
      account: "Team",
      plan: "Team",
      status: "standby",
      live: { pct: 12, resetsAt: now + 3 * hour, observedAt: now - 60_000 },
      passive: { pct: 18, resetsAt: null, observedAt: now - 15 * 60_000 },
      planCap: { used: 120, cap: 1_000, unit: "requests / day" },
      models: ["moonshot/kimi-k2", "zhipu/glm-4.6"],
    },
  ];

  const tiers: ModelTier[] = [
    { id: "frontier", label: "Frontier reasoning", models: ["anthropic/claude-opus", "openai/gpt-5-codex", "google/gemini-pro"] },
    { id: "workhorse", label: "Fast workhorse", models: ["anthropic/claude-sonnet", "moonshot/kimi-k2", "zhipu/glm-4.6"] },
  ];

  const milestones: Milestone[] = [
    { id: "ms-d5", name: "D5 · Desktop control plane", projectId: "tamma-desktop", targetDate: "2026-12-12", progress: 0.42 },
    { id: "ms-d9", name: "D9 · Threads & Config Studio", projectId: "tamma-desktop", targetDate: "2027-01-09", progress: 0.15 },
    { id: "ms-saas", name: "SaaS reliability", projectId: "tamma-saas", targetDate: null, progress: 0.6 },
  ];

  const task = (id: string, title: string, status: TaskItem["status"], priority: TaskItem["priority"], milestoneId: string | null, projectId: string | null, labels: string[] = []): TaskItem => ({
    id,
    title,
    status,
    priority,
    milestoneId,
    projectId,
    source: "linear",
    url: `https://linear.app/tamma/issue/${id}`,
    assignee: status === "backlog" ? null : "orc",
    labels,
  });
  const tasks: TaskItem[] = [
    task("TAM-66", "D5-1 native shell & 4-zone layout", "in_review", "high", "ms-d5", "tamma-desktop", ["desktop"]),
    task("TAM-67", "D5-2 live tammad bridge & multi-project switcher", "in_progress", "urgent", "ms-d5", "tamma-desktop", ["desktop", "ipc"]),
    task("TAM-68", "D5-3 Reading Room inbox & Lawh voting", "in_progress", "high", "ms-d5", "tamma-desktop", ["desktop"]),
    task("TAM-69", "D5-4 turn-scoped diff & PR inspector", "todo", "medium", "ms-d5", "tamma-desktop", ["desktop"]),
    task("TAM-70", "D5-5 persistent browser & simulator panes", "todo", "medium", "ms-d5", "tamma-desktop", ["desktop"]),
    task("TAM-94", "D9-4 Config Studio & routing simulator", "in_progress", "high", "ms-d9", "tamma-desktop", ["config"]),
    task("TAM-95", "D9-4 provider matrix & failover trail", "backlog", "medium", "ms-d9", "tamma-desktop", ["quota"]),
    task("TAM-57", "Fix flaky retry in CI", "in_progress", "urgent", "ms-saas", "tamma-saas", ["bug"]),
    task("TAM-58", "Retry budget telemetry", "backlog", "low", "ms-saas", "tamma-saas"),
    task("TAM-41", "Ship Tamma CLI v1", "done", "high", null, "tamma-cli-v1"),
  ];

  return {
    projects,
    activeProjectId: "tamma-desktop",
    threads: { "tamma-desktop": desktopThread, "tamma-saas": saasThread, scratch: [], lawh: [], "tamma-cli-v1": [] },
    subThreads,
    quota: { provider: "Claude", account: "Max", sessionPct: 62, weeklyPct: 41, level: "ok" },
    autonomy: 75,
    // v2 action-matrix dial summary: the level from which each action is permitted
    // (null = always asks, even at 100).
    actionCatalog: [
      { actionClass: "fs.read", label: "Read project files", at: 1 },
      { actionClass: "fs.write", label: "Edit project files", at: 25 },
      { actionClass: "git.commit", label: "Local git commits", at: 30 },
      { actionClass: "doc.accept.plan", label: "Accept plans", at: 45 },
      { actionClass: "git.push", label: "Push to a branch", at: 60 },
      { actionClass: "forge.pr.create", label: "Open pull requests", at: 65 },
      { actionClass: "deploy.qa", label: "Deploy to staging or QA", at: 75 },
      { actionClass: "forge.pr.merge.non_default", label: "Merge into non-default branches", at: 80 },
      { actionClass: "shell.run", label: "Unclassified shell commands", at: 85 },
      { actionClass: "fs.read.outside", label: "Read files outside the project", at: 90 },
      { actionClass: "forge.pr.merge.default", label: "Merge into the default branch", at: 95 },
      { actionClass: "deploy.production", label: "Deploy to production", at: null },
      { actionClass: "fs.delete.outside", label: "Delete files outside the project", at: null },
      { actionClass: "fs.read.secrets", label: "Read secrets or credentials", at: null },
      { actionClass: "governance.change", label: "Change approval rules or settings", at: null },
    ],
    policyHistory: [{ id: "pol-seed", at: t(600), old: 70, new: 75, surface: "welcome", actor: "you" }],
    decisions: [
      {
        id: "lawh-14",
        projectId: "tamma-desktop",
        pageId: "pg-lawh-14",
        key: "csp-policy",
        revision: 1,
        answerSeq: 3,
        lawhStatus: "open",
        title: "Approve CSP: allow 'unsafe-inline' for style-src only?",
        summary: "Svelte/paneforge set inline style attributes; scripts stay strict 'self'.",
        url: "https://lawh.example.invalid/d/lawh-14",
        contentUrl: "https://content.lawh.example.invalid/v/tamma/desktop/lawh-14/3/index.html",
        quorum: 3,
        context: "dial 75: security policy changes require human acceptance (role: maintainer)",
        status: "pending",
        at: t(12),
        severity: "normal",
        options: [
          { id: "allow-style", label: "Allow for style-src only", detail: "Scripts stay 'self'; no eval.", votes: 2, recommended: true },
          { id: "nonce", label: "Nonce every inline style", detail: "Stricter, needs a build-time hook.", votes: 1 },
          { id: "reject", label: "Reject — keep CSP as is", votes: 0 },
        ],
        myVote: null,
        lockedOption: null,
      },
      {
        id: "lawh-15",
        projectId: "tamma-saas",
        pageId: "pg-lawh-15",
        key: "flaky-retry",
        revision: 1,
        answerSeq: 2,
        lawhStatus: "open",
        title: "Pick fix path for flaky retry",
        summary: "Option A rewrites the retry loop; option B adds jitter. Force-push needs approval.",
        url: "https://lawh.example.invalid/d/lawh-15",
        contentUrl: "https://content.lawh.example.invalid/v/tamma/saas/lawh-15/1/index.html",
        quorum: 2,
        context: "always-escalate: force-push is approved by a human at every dial level",
        status: "pending",
        at: t(19),
        severity: "always_escalate",
        options: [
          { id: "rewrite", label: "A · Rewrite the retry loop", detail: "Force-push to the PR branch.", votes: 1 },
          { id: "jitter", label: "B · Add jitter + cap", detail: "Additive commit, no force-push.", votes: 1, recommended: true },
        ],
        myVote: null,
        lockedOption: null,
      },
      {
        id: "lawh-12",
        projectId: "tamma-desktop",
        pageId: "pg-lawh-12",
        key: "shell-primitives",
        revision: 1,
        answerSeq: 3,
        lawhStatus: "answered",
        title: "Adopt bits-ui + paneforge for the shell",
        summary: "Headless, accessible primitives; Tailwind v4 tokens.",
        url: "https://lawh.example.invalid/d/lawh-12",
        contentUrl: "https://content.lawh.example.invalid/v/tamma/desktop/lawh-12/2/index.html",
        quorum: 3,
        decidedBy: { who: "Maintainer", surface: "mobile", at: t(290) },
        status: "decided",
        at: t(300),
        severity: "normal",
        options: [
          { id: "bits", label: "bits-ui + paneforge", votes: 3, recommended: true },
          { id: "custom", label: "Hand-rolled primitives", votes: 0 },
        ],
        myVote: "bits",
        lockedOption: "bits",
      },
    ],
    preview: null,
    simulator: null,
    accounts,
    tiers,
    failover: [
      { id: "fo-1", at: t(180), from: "claude-max", to: "codex-pro", reason: "exhausted", task: "D2-5 fixtures" },
      { id: "fo-2", at: t(95), from: "codex-pro", to: "claude-max", reason: "recovered", task: "D2-5 fixtures" },
      { id: "fo-3", at: t(35), from: "gemini-ultra", to: "kimi-team", reason: "error", task: "Icon set" },
    ],
    config: structuredClone(DEFAULT_CONFIG),
    proposals: [],
    tasks,
    milestones,
    diffs: [
      {
        id: "diff-d5-1-turn-7",
        projectId: "tamma-desktop",
        scope: "turn",
        label: "Turn 7 · @astra · navigation guard",
        at: t(6),
        files: [
          diffFile(
            "apps/desktop/src-tauri/src/shell.rs",
            "modified",
            [
              "@@ -12,8 +12,10 @@ pub fn is_allowed_navigation(url: &Url, dev: bool) -> bool {",
              "     match (url.scheme(), url.host_str()) {",
              "         (\"tauri\", Some(\"localhost\")) => true,",
              "-        (\"http\" | \"https\", _) => true,",
              "+        (\"http\" | \"https\", Some(\"tauri.localhost\")) => true,",
              "+        (\"http\", Some(\"localhost\")) if dev => url.port() == Some(1420),",
              "         _ => false,",
              "     }",
              " }",
            ].join("\n"),
          ),
          diffFile(
            "apps/desktop/src-tauri/tauri.conf.json",
            "modified",
            [
              "@@ -27,3 +27,3 @@",
              "     \"security\": {",
              "-      \"csp\": null,",
              "+      \"csp\": \"default-src 'self'; script-src 'self'; object-src 'none'; frame-src 'none'\",",
              "       \"freezePrototype\": true,",
            ].join("\n"),
          ),
          diffFile(
            "apps/desktop/src/lib/stores/batcher.ts",
            "added",
            [
              "@@ -0,0 +1,6 @@",
              "+/** Coalesce IPC events into one reactive update per frame. */",
              "+export const FRAME_MS = 16;",
              "+export const BURST_FRAME_MS = 33;",
              "+export function nextWindow(burst: boolean): number {",
              "+  return burst ? BURST_FRAME_MS : FRAME_MS;",
              "+}",
            ].join("\n"),
          ),
        ],
      },
    ],
    usage: demoUsageHistory(now),
    checkpoints: demoCheckpoints(now),
    context: demoContext(),
  };
}
