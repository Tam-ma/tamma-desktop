/**
 * Pure projection reducer: applies a batch of daemon/shell events to the UI
 * state in place (works on plain objects in tests and on `$state` proxies in
 * the store) and returns UI effects (auto-open, menu, routes) for the shell.
 */
import type {
  DaemonEvent,
  DeepLinkRoute,
  LawhDecision,
  LifecycleState,
  MenuAction,
  OrcItem,
  PreviewState,
  Project,
  QuotaState,
  SimulatorState,
  SubThread,
} from "../ipc/types";

/** Renderer-side caps; older history pages in from the daemon on demand. */
export const MAX_THREAD_ITEMS = 10_000;
export const MAX_SUBTHREAD_LINES = 5_000;

export type RightTab = "lawh" | "browser" | "simulator" | "diff";

export type Effect =
  | { type: "attention"; tab: RightTab }
  | { type: "menu"; action: MenuAction }
  | { type: "route"; route: DeepLinkRoute; requiresConfirmation: boolean }
  | { type: "notice"; level: "info" | "error"; message: string };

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
      // Keep the user's current selection if it still exists.
      const keep = state.activeProjectId !== null && s.projects.some((p) => p.id === state.activeProjectId);
      if (!keep) state.activeProjectId = s.activeProjectId;
      return;
    }
    case "project.upsert":
      upsertById(state.projects, event.project);
      return;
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
    case "lawh.decision":
      upsertById(state.decisions, event.decision);
      if (event.decision.status === "pending") effects.push({ type: "attention", tab: "lawh" });
      return;
    case "preview.started":
      state.preview = event.preview;
      effects.push({ type: "attention", tab: "browser" });
      return;
    case "simulator.booted":
      state.simulator = event.simulator;
      effects.push({ type: "attention", tab: "simulator" });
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
