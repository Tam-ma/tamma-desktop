/**
 * Pure projection reducer: applies a batch of daemon/shell events to the UI
 * state in place (works on plain objects in tests and on `$state` proxies in
 * the store) and returns UI effects (auto-open, menu, routes) for the shell.
 */
import { DEFAULT_CONFIG, type StudioConfig } from "../config/studio";
import type {
  ActionClassThreshold,
  ConfigProposal,
  DaemonEvent,
  DaemonInfo,
  DeepLinkRoute,
  FailoverEntry,
  LawhDecision,
  LifecycleState,
  LiveConnectionState,
  MenuAction,
  Milestone,
  ModelTier,
  OrcItem,
  PolicyChange,
  PreviewState,
  Project,
  ProviderAccount,
  QuotaState,
  SimulatorState,
  StoredEvent,
  SubThread,
  TaskItem,
  TurnDiff,
} from "../ipc/types";
import type { AnnounceFamily } from "../a11y/announcer.svelte";
import type { Checkpoint } from "../inspect/pr";
import type { ContextWindow } from "../usage/limits";
import type { UsageRecord } from "../usage/model";
import { applyStoredEvents, syncQuotaPill } from "./projection";

/** Renderer-side caps; older history pages in from the daemon on demand. */
export const MAX_THREAD_ITEMS = 10_000;
export const MAX_SUBTHREAD_LINES = 5_000;
/** Usage history rows kept in memory (~90 days of turns). */
export const MAX_USAGE_RECORDS = 50_000;
export const MAX_CHECKPOINTS = 500;
export const MAX_POLICY_HISTORY = 200;

export type RightTab = "lawh" | "browser" | "simulator" | "diff";

export type Effect =
  | { type: "attention"; tab: RightTab }
  | { type: "menu"; action: MenuAction }
  | { type: "route"; route: DeepLinkRoute; requiresConfirmation: boolean }
  | { type: "notice"; level: "info" | "error"; message: string }
  /** A committed dial change (drives the mid-run policy toast + announcements). */
  | { type: "policy"; change: PolicyChange }
  /** An engine-state transition for the 3-verbosity screen-reader announcer (D6-6). */
  | { type: "announce"; family: AnnounceFamily; params: Record<string, string | number> };

export interface DaemonState {
  lifecycle: LifecycleState;
  projects: Project[];
  activeProjectId: string | null;
  threads: Record<string, OrcItem[]>;
  subThreads: SubThread[];
  quota: QuotaState;
  autonomy: number;
  decisions: LawhDecision[];
  preview: PreviewState | null;
  simulator: SimulatorState | null;
  accounts: ProviderAccount[];
  tiers: ModelTier[];
  failover: FailoverEntry[];
  /** The committed (daemon) Config Studio config. */
  config: StudioConfig;
  proposals: ConfigProposal[];
  tasks: TaskItem[];
  milestones: Milestone[];
  diffs: TurnDiff[];
  usage: UsageRecord[];
  checkpoints: Checkpoint[];
  context: ContextWindow | null;
  /** D4 action-catalog thresholds (empty until the read model reports them). */
  actionCatalog: ActionClassThreshold[];
  /** Audited dial changes (`POLICY.AUTONOMY.CHANGED`), newest last. */
  policyHistory: PolicyChange[];
  /** Live tammad link (null in demo sessions). */
  live: { state: LiveConnectionState; daemon: DaemonInfo | null; reason: string | null } | null;
  /** Bounded raw DCB log + cursor (live sessions). */
  dcb: StoredEvent[];
  lastSeq: string;
  /** Monotonic count of applied events, for diagnostics/tests. */
  applied: number;
}

export function initialDaemonState(): DaemonState {
  return {
    lifecycle: "starting",
    projects: [],
    activeProjectId: null,
    threads: {},
    subThreads: [],
    quota: { provider: "—", account: "—", sessionPct: null, weeklyPct: null, level: "unknown" },
    autonomy: 75,
    decisions: [],
    preview: null,
    simulator: null,
    accounts: [],
    tiers: [],
    failover: [],
    config: structuredClone(DEFAULT_CONFIG),
    proposals: [],
    tasks: [],
    milestones: [],
    diffs: [],
    usage: [],
    checkpoints: [],
    context: null,
    actionCatalog: [],
    policyHistory: [],
    live: null,
    dcb: [],
    lastSeq: "0",
    applied: 0,
  };
}

function capTail<T>(arr: T[], max: number): void {
  if (arr.length > max) arr.splice(0, arr.length - max);
}

function threadFor(state: DaemonState, projectId: string): OrcItem[] {
  let thread = state.threads[projectId];
  if (!thread) {
    thread = [];
    state.threads[projectId] = thread;
  }
  return thread;
}

/** Insert or replace by id so reconnect/snapshot replays never duplicate rows. */
function upsertById<T extends { id: string }>(arr: T[], item: T): void {
  for (let i = arr.length - 1; i >= 0; i--) {
    if (arr[i]?.id === item.id) {
      arr[i] = item;
      return;
    }
  }
  arr.push(item);
}

/** Append one audited dial change (idempotent by id) and apply the committed value. */
export function recordPolicyChange(state: DaemonState, change: PolicyChange, effects: Effect[]): void {
  if (state.policyHistory.some((c) => c.id === change.id)) return;
  state.policyHistory.push(change);
  capTail(state.policyHistory, MAX_POLICY_HISTORY);
  state.autonomy = change.new;
  effects.push({ type: "policy", change });
}

export function applyEvent(state: DaemonState, event: DaemonEvent, effects: Effect[]): void {
  state.applied += 1;
  switch (event.kind) {
    case "snapshot": {
      const s = event.snapshot;
      state.projects = s.projects;
      state.threads = s.threads;
      state.subThreads = s.subThreads;
      state.quota = s.quota;
      state.autonomy = s.autonomy;
      state.decisions = s.decisions;
      state.preview = s.preview;
      state.simulator = s.simulator;
      state.accounts = s.accounts;
      state.tiers = s.tiers;
      state.failover = s.failover;
      state.config = s.config;
      state.proposals = s.proposals;
      state.tasks = s.tasks;
      state.milestones = s.milestones;
      state.diffs = s.diffs;
      state.usage = s.usage ?? [];
      state.checkpoints = s.checkpoints ?? [];
      state.context = s.context ?? null;
      state.actionCatalog = s.actionCatalog ?? [];
      state.policyHistory = s.policyHistory ?? [];
      // Keep the user's current selection if it still exists.
      const keep = state.activeProjectId !== null && s.projects.some((p) => p.id === state.activeProjectId);
      if (!keep) state.activeProjectId = s.activeProjectId;
      return;
    }
    case "project.upsert": {
      const prior = state.projects.find((p) => p.id === event.project.id);
      upsertById(state.projects, event.project);
      if (prior && prior.status !== event.project.status) {
        effects.push({ type: "announce", family: "workflow", params: { name: event.project.name, status: event.project.status } });
      }
      return;
    }
    case "orc.item": {
      const thread = threadFor(state, event.projectId);
      upsertById(thread, event.item);
      capTail(thread, MAX_THREAD_ITEMS);
      return;
    }
    case "orc.delta": {
      const thread = threadFor(state, event.projectId);
      // Deltas almost always target the newest row: scan from the tail.
      for (let i = thread.length - 1; i >= 0; i--) {
        const item = thread[i];
        if (item?.id === event.itemId && item.kind === "message") {
          item.text += event.text;
          item.streaming = !event.done;
          return;
        }
      }
      return;
    }
    case "subthread.upsert": {
      const existing = state.subThreads.find((s) => s.id === event.subThread.id);
      if (existing) Object.assign(existing, event.subThread);
      else state.subThreads.push({ ...event.subThread, lines: [] });
      return;
    }
    case "subthread.line": {
      const sub = state.subThreads.find((s) => s.id === event.subThreadId);
      if (!sub) return;
      upsertById(sub.lines, event.line);
      capTail(sub.lines, MAX_SUBTHREAD_LINES);
      return;
    }
    case "steer.mirrored": {
      const thread = threadFor(state, event.projectId);
      upsertById(thread, event.card);
      capTail(thread, MAX_THREAD_ITEMS);
      return;
    }
    case "quota":
      state.quota = event.quota;
      return;
    case "autonomy":
      state.autonomy = event.value;
      return;
    case "policy.changed":
      recordPolicyChange(state, event.change, effects);
      return;
    case "lawh.decision": {
      const wasPending = state.decisions.some((d) => d.id === event.decision.id && d.status === "pending");
      upsertById(state.decisions, event.decision);
      if (event.decision.status === "pending") effects.push({ type: "attention", tab: "lawh" });
      if (event.decision.status === "pending" && !wasPending) {
        effects.push({ type: "announce", family: event.decision.severity === "always_escalate" ? "escalation" : "decision", params: { title: event.decision.title, state: "pending" } });
      }
      return;
    }
    case "preview.started":
      state.preview = event.preview;
      effects.push({ type: "attention", tab: "browser" });
      return;
    case "simulator.booted":
      state.simulator = event.simulator;
      effects.push({ type: "attention", tab: "simulator" });
      return;
    case "account.upsert":
      upsertById(state.accounts, event.account);
      syncQuotaPill(state);
      return;
    case "failover":
      upsertById(state.failover, event.entry);
      if (event.entry.reason === "recovered") {
        effects.push({ type: "notice", level: "info", message: `Quota recovered — switched back to ${event.entry.to}` });
      }
      effects.push({ type: "announce", family: event.entry.reason === "manual" || event.entry.reason === "recovered" ? "provider_switch" : "failover", params: { from: event.entry.from, to: event.entry.to, reason: event.entry.reason } });
      return;
    case "config":
      state.config = event.config;
      return;
    case "config.proposal":
      upsertById(state.proposals, event.proposal);
      return;
    case "task.upsert":
      upsertById(state.tasks, event.task);
      return;
    case "diff":
      upsertById(state.diffs, event.diff);
      effects.push({ type: "attention", tab: "diff" });
      return;
    case "tammad.connection":
      state.live = { state: event.state, daemon: event.daemon ?? state.live?.daemon ?? null, reason: event.reason ?? null };
      if (event.state === "disconnected") {
        effects.push({ type: "notice", level: "error", message: `tammad disconnected${event.reason ? ` — ${event.reason}` : ""}` });
      }
      effects.push({ type: "announce", family: "transport", params: { state: event.state } });
      return;
    case "tammad.events":
      applyStoredEvents(state, event.events, event.reset, effects);
      return;
    case "shell.lifecycle":
      state.lifecycle = event.state;
      return;
    case "shell.deep_link":
      effects.push({ type: "route", route: event.route, requiresConfirmation: event.requiresConfirmation });
      return;
    case "shell.deep_link_rejected":
      effects.push({ type: "notice", level: "error", message: `Link rejected: ${event.message}` });
      return;
    case "shell.menu":
      effects.push({ type: "menu", action: event.action });
      return;
    default: {
      // Unknown future event kinds are ignored, never misinterpreted.
      const _exhaustive: never = event;
      void _exhaustive;
      return;
    }
  }
}

export function applyBatch(state: DaemonState, batch: readonly DaemonEvent[]): Effect[] {
  const effects: Effect[] = [];
  for (const e of batch) applyEvent(state, e, effects);
  return effects;
}
