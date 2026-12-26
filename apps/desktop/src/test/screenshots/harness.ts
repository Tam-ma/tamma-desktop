/**
 * Screenshot harness entry (development only, see index.html). Uses the test
 * fixtures, so it must stay under `src/test/` and out of the product bundle.
 */
import { mount } from "svelte";
// Load the add-project target before the App graph: the dev server evaluates modules in import
// order, and the App imports reach `new-project.svelte.ts` (which reads `THIS_COMPUTER` at
// construction) before this module would otherwise have run.
import "../../lib/shell/new-project.svelte";
import App from "../../App.svelte";
import "../../app.css";
import { i18n } from "../../lib/i18n/i18n.svelte";
import { SETTINGS_SECTIONS } from "../../lib/settings/pages";
import { overviewStatusFingerprint } from "../../lib/overview/model";
import { statusAnswers } from "../../lib/overview/status-answer.svelte";
import { approvalRecords } from "../../lib/stores/approval-records.svelte";
import { daemon } from "../../lib/stores/daemon.svelte";
import { devruns } from "../../lib/devruns/devruns.svelte";
import type { ChromePlatform, WindowController } from "../../lib/shell/window-chrome.svelte";
import { ui, type SettingsSection, type ThemePref } from "../../lib/stores/ui.svelte";
import { usage } from "../../lib/stores/usage.svelte";
import type { LimitAccount } from "../../lib/usage/limits";
import { DemoTransport } from "../fixtures/demo-transport";

const query = new URLSearchParams(location.search);
const scene = query.get("scene") ?? "thread";
const theme = (query.get("theme") ?? "dark") as ThemePref;

localStorage.clear();
ui.load();
ui.setTheme(theme);
if (query.get("lang") === "ar") {
  i18n.setExperimental(["arabic"]);
  i18n.setLocale("ar");
}

const target = document.getElementById("app");
if (!target) throw new Error("#app mount point missing");
/** Stand-in window so the title bar can be drawn for each platform in a browser. */
function previewWindow(platform: ChromePlatform): WindowController {
  let maximized = query.get("maximized") === "true";
  return {
    platform,
    minimize: async () => {},
    toggleMaximize: async () => {
      maximized = !maximized;
    },
    close: async () => {},
    isMaximized: async () => maximized,
    isFullscreen: async () => false,
  };
}

const chrome = query.get("chrome") as ChromePlatform | null;
const transport = new DemoTransport({
  replyDelayMs: 0,
  ...(query.get("lang") === "ar" ? { experimental: ["arabic"] } : {}),
});
mount(App, {
  target,
  props: { transport, ...(chrome ? { chrome: previewWindow(chrome) } : {}) },
});

/**
 * Provider health scenes: `provider-health` (an account ran out; the Orchestrator says so in
 * the chat, the status bar counts the accounts with an issue), `provider-health-open` (the
 * same with the account list open) and `provider-health-ok` (every account ready).
 */
function providerHealthScene(variant: "issues" | "open" | "ok"): void {
  const now = Date.now();
  const resetsAt = new Date(2026, 11, 18, 19, 0).getTime();
  const acct = (id: string, provider: string, label: string, extra: Partial<LimitAccount> = {}): LimitAccount => ({
    id, provider, label, plan: "", authProfile: "", environment: "local", status: "standby",
    windows: [], credits: [], stale: false, unavailable: false, checkedAt: now, ...extra,
  });
  const ok = [
    acct("claude-msd", "claude", "claude-msd", { status: "active" }),
    acct("codex", "codex", "Work"),
    acct("gemini", "Gemini", "Ultra"),
    acct("kimi", "kimi", "kimi-code"),
    acct("glm", "GLM", "Work"),
  ];
  const issues = [
    acct("claude-msd", "claude", "claude-msd", { status: "active" }),
    acct("kimi", "kimi", "kimi-code", { status: "exhausted", limit: { state: "out", usedPct: 100, window: "weekly", resetsAt, source: "exact", checkedAt: now, stale: false } }),
    acct("codex", "codex", "Work", { reason: "auth_required", checkEnabled: false }),
    acct("gemini", "Gemini", "Ultra", { status: "cooldown" }),
    acct("glm", "GLM", "Work", { limit: { state: "near", usedPct: 92, window: "5h", resetsAt: now + 2.5 * 3_600_000, source: "exact", checkedAt: now, stale: false } }),
  ];
  // The scene's accounts stay as drawn: no reading replaces them.
  usage.refresh = async () => {};
  usage.checkAll = async () => {};
  usage.snapshot = variant === "ok" ? ok : issues;
  daemon.state.failover = variant === "ok" ? [] : [
    { id: "scene-f1", at: now - 42 * 60_000, from: "gemini", to: "claude-msd", reason: "error", task: "" },
    { id: "scene-f2", at: now - 4 * 60_000, from: "kimi", to: "claude-msd", reason: "exhausted", task: "" },
  ];
  const projectId = daemon.state.activeProjectId;
  if (variant !== "ok" && projectId) {
    transport.inject({
      kind: "tammad.events",
      highWater: "900001",
      reset: false,
      events: [{
        seq: "900001",
        event_id: "provider-health-scene",
        type: "ORC.MESSAGE.APPENDED",
        schema_version: 1,
        recorded_at: new Date(now).toISOString(),
        correlation_id: "provider-health-scene",
        payload: {
          projectId, author: "orc", kind: "provider.health", messageId: "provider-health-scene",
          text: "kimi-code is out until Dec 18 19:00; I'll use claude-msd meanwhile.",
          providerHealth: {
            event: "out",
            account: { accountId: "kimi", provider: "kimi", account: "kimi-code" },
            resetsAt,
            fallback: { accountId: "claude-msd", provider: "claude", account: "claude-msd" },
          },
        },
        tags: [{ key: "projectId", value: projectId }],
      }],
    });
  }
  if (variant === "open") {
    setTimeout(() => document.querySelector<HTMLElement>('[data-testid="provider-health"]')?.click(), 50);
  }
}

/**
 * `approval-records` (#590): the store keeps refusing answered approvals' records, so the
 * health check reports them waiting and the status bar says they are not saved yet.
 */
function approvalRecordsScene(): void {
  transport.setHealthFindings([{ code: "APPROVAL_RECORDS_PENDING", detail: "3 approval records wait to be written to the store", healable: false }]);
  void daemon.request("daemon_call", { op: { op: "daemon_health_check" } }).then((answer) => approvalRecords.applyHealth(answer));
}

/** `chat-queue` (#976): Tamma is reading one message, two wait, and one was cut off when Tamma stopped. */
function chatQueueScene(): void {
  const projectId = daemon.state.activeProjectId;
  if (!projectId) return;
  transport.chatQueue = [
    { queue_id: "scene-q1", text: "Add the export button to the report page", state: "interrupted", attachments: [] },
    { queue_id: "scene-q2", text: "Check the failing test on the settings page", state: "picked", attachments: [] },
    { queue_id: "scene-q3", text: "Also update the changelog", state: "waiting", attachments: [] },
    { queue_id: "scene-q4", text: "Here is the stack trace from the last run", state: "waiting", attachments: ["pasted-1.txt"] },
  ];
  daemon.chatSessions = { ...daemon.chatSessions, [projectId]: "scene-turn" };
  ui.setDraft(projectId, "And rename the save button");
  void daemon.loadQueue(projectId);
}

/**
 * `chat-queue-paused` (#980 review): the accounts ran out while Tamma read a message that had
 * already started a run, so the waiting ones are on hold; an earlier reply was stopped.
 */
function chatQueuePausedScene(): void {
  const projectId = daemon.state.activeProjectId;
  if (!projectId) return;
  transport.chatQueue = [
    { queue_id: "scene-q1", text: "Fix the date format in the invoice export", state: "failed", failure: "cancelled", attachments: [] },
    { queue_id: "scene-q2", text: "Add the export button to the report page", state: "failed", failure: "quota_exhausted", started: true, attachments: [] },
    { queue_id: "scene-q3", text: "Also update the changelog", state: "waiting", attachments: [] },
    { queue_id: "scene-q4", text: "Here is the stack trace from the last run", state: "waiting", attachments: ["pasted-1.txt"] },
  ];
  transport.chatPause = { paused: "quota_exhausted", resumes_itself: true };
  ui.setDraft(projectId, "And rename the save button");
  void daemon.loadQueue(projectId);
}

function applyScene(): void {
  if (scene.startsWith("settings-")) {
    // settings-<section> or settings-<section>-<page>, e.g. settings-ai-accounts-fallback.
    // Older scene names (settings-providers-fallback) go through the legacy section ids.
    const rest = scene.slice("settings-".length);
    const section = SETTINGS_SECTIONS.find((s) => rest === s.id || rest.startsWith(`${s.id}-`));
    if (section) ui.showSettings(section.id, rest.slice(section.id.length + 1) || undefined);
    else {
      const [legacy, ...page] = rest.split("-");
      ui.showSettings(legacy as SettingsSection, page.join("-") || undefined);
    }
  }
  else if (scene === "palette") ui.paletteOpen = true;
  else if (scene === "usage") ui.openUsage("limits");
  else if (scene === "welcome") ui.openView("welcome");
  else if (scene === "inbox") ui.openView("inbox");
  else if (scene === "quit") ui.quitCount = 3;
  else if (scene === "right") ui.openRight("lawh");
  else if (scene === "overview") {
    const pid = daemon.state.activeProjectId ?? daemon.state.projects[0]?.id ?? "demo";
    daemon.state.milestones = [
      { id: "ms-d15", name: "Epic D15: Flow Catalog & Overview", projectId: pid, targetDate: "2026-12-30", progress: 0.6 },
    ];
    daemon.state.tasks = [
      { id: "D15-1", title: "15 canonical roles & tiered Settings", status: "done", priority: "high", milestoneId: "ms-d15", projectId: pid, source: "linear", url: "", assignee: "Developer", labels: [] },
      { id: "D15-26", title: "Live status-answer & right-pane overview", status: "in_progress", priority: "urgent", milestoneId: "ms-d15", projectId: pid, source: "linear", url: "", assignee: "Developer", labels: [] },
      { id: "D15-27", title: "Wave 7 real-run evidence review", status: "todo", priority: "medium", milestoneId: "ms-d15", projectId: pid, source: "linear", url: "", assignee: null, labels: [] },
      { id: "D15-28", title: "Arabic copy pass for the Overview", status: "in_review", priority: "medium", milestoneId: "ms-d15", projectId: pid, source: "linear", url: "", assignee: "Layla", labels: [] },
    ];
    daemon.state.workflowRuns = {
      "wf-overview": {
        workflowId: "wf-overview",
        projectId: pid,
        definitionId: "adl.feature",
        issueId: "D15-26",
        source: "local",
        status: "running",
        currentStageId: "implement",
        stages: {
          plan: { stageId: "plan", title: "Plan", status: "done", documentId: "doc-plan-d15" },
          implement: { stageId: "implement", title: "Implement", status: "running" },
          review: { stageId: "review", title: "Review", status: "waiting", failure: { code: "WAIT", message: "Awaiting reviewer sign-off", details: null } },
          merge: { stageId: "merge", title: "Merge", status: "waiting" },
        },
        updatedAt: Date.now(),
      },
    };
    daemon.state.subThreads = [
      { id: "sub-tree", workflowId: "wf-overview", projectId: pid, agent: "developer", title: "Status tree", status: "running", lines: [] },
      { id: "sub-map", workflowId: "wf-overview", projectId: pid, agent: "tester", title: "RTL & a11y", status: "waiting", lines: [] },
    ];
    // The Status section reads the status-answer flow's sourced claims for this state.
    const wf = (id: string, cursor?: number) => `tamma://workflow/${id}${cursor ? `?cursor=${cursor}` : ""}`;
    const claim = (bucket: string, statement: string, sourceId: string, link: string, waitingOn: string | null = null) => ({
      bucket, entity_key: sourceId, statement, waiting_on: waitingOn, source_id: sourceId, source_link: link, state: "",
    });
    transport.setStatusAnswer({
      claims: [
        claim("waiting", "RTL & a11y — waiting on your approval", "thread:m-41", "tamma://inbox", "You"),
        claim("waiting", "D15-26 Review — awaiting reviewer sign-off", "run:wf-overview", wf("wf-overview"), "the reviewer"),
        claim("next", "D15-26 — running (Implement)", "event:184", wf("wf-overview", 184)),
        claim("next", "D15-27 Wave 7 real-run evidence review — queued", "issue-link:thr-27", "tamma://inbox"),
        claim("done", "D15-26 Plan — accepted", "event:171", wf("wf-overview", 171)),
        claim("done", "D15-1 15 canonical roles & tiered Settings — merged", "issue-link:thr-1", "https://github.com/Tam-ma/tamma-desktop/pull/893"),
      ],
      stale_items: [
        {
          entity_key: "pr:893",
          stale_source_id: "pr-893-body",
          stale_link: "https://github.com/Tam-ma/tamma-desktop/pull/893",
          stale_claim: "PR #893 body: status-answer goes in a separate PR",
          live_source_id: "run:wf-overview",
          live_link: wf("wf-overview"),
          live_state: "running",
          suggested_action: "Update the PR body: status-answer merged in #894.",
        },
      ],
      notes: [],
    });
    void statusAnswers.refresh(pid, (op) => daemon.call(op), overviewStatusFingerprint(daemon.state, daemon.approvals, pid));
    ui.openRight("overview");
  }
  else if (scene === "empty" && daemon.scratch) daemon.selectProject(daemon.scratch.id);
  else if (scene === "zen") ui.toggleZen();
  else if (scene === "provider-health") providerHealthScene("issues");
  else if (scene === "provider-health-open") providerHealthScene("open");
  else if (scene === "provider-health-ok") providerHealthScene("ok");
  else if (scene === "approval-records") approvalRecordsScene();
  else if (scene === "chat-queue") chatQueueScene();
  else if (scene === "chat-queue-paused") chatQueuePausedScene();
  else if (scene === "devrun-abort") {
    // A coding run's card that offers the choice that ends the run, under the card's Cancel.
    transport.waitOnRedEdit();
    void devruns.refresh();
  }
}

// Let the fixture stream land before switching scene, then signal readiness.
setTimeout(() => {
  applyScene();
  setTimeout(() => document.body.setAttribute("data-ready", "true"), 350);
}, 350);
