/**
 * Pure projection reducer: applies a batch of daemon/shell events to the UI
 * state in place (works on plain objects in tests and on `$state` proxies in
 * the store) and returns UI effects (auto-open, menu, routes) for the shell.
 */
import { DEFAULT_CONFIG, type StudioConfig } from "../config/studio";
import {
  DEFAULT_AGENT_MESSAGING_SETTINGS,
  type ActionClassThreshold,
  type AgentMessagingSettings,
  type AgentMessageSentItem,
  type AgentWaitItem,
  type ConfigProposal,
  type DaemonEvent,
  type DaemonInfo,
  type DeepLinkRoute,
  type FailoverEntry,
  type LawhDecision,
  type LifecycleState,
  type LiveConnectionState,
  type MenuAction,
  type Milestone,
  type ModelTier,
  type OrcItem,
  type PolicyChange,
  type PreviewState,
  type Project,
  type ProviderAccount,
  type QuotaState,
  type SenderKind,
  type SimulatorState,
  type StoredEvent,
  type SubThread,
  type TaskItem,
  type TurnDiff,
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
  | { type: "quit_prompt"; count: number }
  | { type: "thread"; id: string }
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
  /** Unread agent-sent message IDs keyed by target thread/project ID. */
  unreadAgentMessages: Record<string, string[]>;
  /** Known thread titles learned from events or RPC lookups, keyed by thread ID. */
  threadTitles: Record<string, string>;
  /** Local catalog settings under `agents.messaging` (`config.set_local`). */
  agentMessaging: AgentMessagingSettings;
  /** Live tammad link (null before discovery). */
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
    unreadAgentMessages: {},
    threadTitles: {},
    agentMessaging: { ...DEFAULT_AGENT_MESSAGING_SETTINGS },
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

export function rememberThreadTitle(state: DaemonState, threadId: string | null | undefined, title: string | null | undefined): void {
  if (threadId && title && title.trim().length > 0) state.threadTitles[threadId] = title.trim();
}

function addUnread(state: DaemonState, key: string, messageId: string): void {
  if (!key || key === state.activeProjectId) return;
  const list = (state.unreadAgentMessages[key] ??= []);
  if (!list.includes(messageId)) list.push(messageId);
}

export function markUnreadAgentThread(state: DaemonState, threadId: string, messageId: string, projectId?: string | null): void {
  addUnread(state, threadId, messageId);
  if (projectId && projectId !== threadId) addUnread(state, projectId, messageId);
  const sub = state.subThreads.find((s) => s.id === threadId);
  if (sub && sub.projectId !== threadId) addUnread(state, sub.projectId, messageId);
}

export interface AgentInboundInput {
  threadId: string;
  projectId?: string | null;
  messageId: string;
  text?: string | null;
  senderKind: SenderKind;
  senderThreadId?: string | null;
  senderAttemptId?: string | null;
  senderThreadTitle?: string | null;
  hop: number;
  at: number;
}

export function recordAgentMessageInbound(state: DaemonState, input: AgentInboundInput): void {
  rememberThreadTitle(state, input.senderThreadId, input.senderThreadTitle);
  if (input.senderKind !== "agent") return;
  markUnreadAgentThread(state, input.threadId, input.messageId, input.projectId);
  if (!input.text) return;

  const sub = state.subThreads.find((s) => s.id === input.threadId);
  if (sub) {
    upsertById(sub.lines, {
      id: input.messageId,
      who: "agent",
      text: input.text,
      at: input.at,
      senderKind: "agent",
      senderThreadId: input.senderThreadId ?? null,
      senderAttemptId: input.senderAttemptId ?? null,
      senderThreadTitle: input.senderThreadTitle ?? null,
      hop: input.hop,
    });
    capTail(sub.lines, MAX_SUBTHREAD_LINES);
  }

  const timelineKey = input.projectId ?? (sub ? null : input.threadId);
  if (timelineKey) {
    const thread = threadFor(state, timelineKey);
    upsertById(thread, {
      kind: "message",
      id: input.messageId,
      role: "user",
      author: input.senderThreadTitle ?? input.senderThreadId ?? "agent",
      text: input.text,
      at: input.at,
      streaming: false,
      senderKind: "agent",
      senderThreadId: input.senderThreadId ?? null,
      senderAttemptId: input.senderAttemptId ?? null,
      senderThreadTitle: input.senderThreadTitle ?? null,
      hop: input.hop,
    });
    capTail(thread, MAX_THREAD_ITEMS);
  }
}

export interface AgentSentInput {
  fromThreadId: string;
  toThreadId: string;
  fromThreadTitle?: string | null;
  toThreadTitle?: string | null;
  messageId: string;
  mode: string;
  outcome: string;
  at: number;
  senderProjectId?: string | null;
  targetProjectId?: string | null;
}

export function recordAgentMessageSent(state: DaemonState, input: AgentSentInput): void {
  rememberThreadTitle(state, input.fromThreadId, input.fromThreadTitle);
  rememberThreadTitle(state, input.toThreadId, input.toThreadTitle);
  const senderKey = input.senderProjectId ?? input.fromThreadId;
  const thread = threadFor(state, senderKey);
  const item: AgentMessageSentItem = {
    kind: "agent_sent",
    id: `agent-sent-${input.messageId}`,
    fromThreadId: input.fromThreadId,
    toThreadId: input.toThreadId,
    toThreadTitle: input.toThreadTitle ?? null,
    messageId: input.messageId,
    mode: input.mode,
    outcome: input.outcome,
    at: input.at,
  };
  upsertById(thread, item);
  capTail(thread, MAX_THREAD_ITEMS);
  markUnreadAgentThread(state, input.toThreadId, input.messageId, input.targetProjectId);
}

export interface AgentWaitStartInput {
  id: string;
  fromThreadId: string;
  targetThreadId: string;
  targetThreadTitle?: string | null;
  at: number;
  senderProjectId?: string | null;
}

export function recordAgentWaitStarted(state: DaemonState, input: AgentWaitStartInput): void {
  rememberThreadTitle(state, input.targetThreadId, input.targetThreadTitle);
  const senderKey = input.senderProjectId ?? input.fromThreadId;
  const thread = threadFor(state, senderKey);
  const item: AgentWaitItem = {
    kind: "agent_wait",
    id: input.id,
    fromThreadId: input.fromThreadId,
    targetThreadId: input.targetThreadId,
    targetThreadTitle: input.targetThreadTitle ?? null,
    status: "waiting",
    at: input.at,
  };
  upsertById(thread, item);
  capTail(thread, MAX_THREAD_ITEMS);
}

export interface AgentWaitFinishInput {
  id?: string | null;
  fromThreadId: string;
  targetThreadId: string;
  targetThreadTitle?: string | null;
  timedOut: boolean;
  at: number;
  senderProjectId?: string | null;
}

export function recordAgentWaitFinished(state: DaemonState, input: AgentWaitFinishInput): void {
  rememberThreadTitle(state, input.targetThreadId, input.targetThreadTitle);
  const senderKey = input.senderProjectId ?? input.fromThreadId;
  const thread = threadFor(state, senderKey);
  for (let i = thread.length - 1; i >= 0; i--) {
    const row = thread[i];
    if (
      row?.kind === "agent_wait" &&
      ((input.id && row.id === input.id) || (row.targetThreadId === input.targetThreadId && row.status === "waiting"))
    ) {
      row.status = input.timedOut ? "timed_out" : "finished";
      row.timedOut = input.timedOut;
      row.finishedAt = input.at;
      if (input.targetThreadTitle) row.targetThreadTitle = input.targetThreadTitle;
      return;
    }
  }
  const fallback: AgentWaitItem = {
    kind: "agent_wait",
    id: input.id ?? `agent-wait-${input.fromThreadId}-${input.targetThreadId}-${input.at}`,
    fromThreadId: input.fromThreadId,
    targetThreadId: input.targetThreadId,
    targetThreadTitle: input.targetThreadTitle ?? null,
    status: input.timedOut ? "timed_out" : "finished",
    timedOut: input.timedOut,
    at: input.at,
    finishedAt: input.at,
  };
  upsertById(thread, fallback);
  capTail(thread, MAX_THREAD_ITEMS);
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
    case "thread.message.queued":
      recordAgentMessageInbound(state, {
        threadId: event.threadId,
        projectId: event.projectId ?? null,
        messageId: event.messageId,
        text: event.text ?? null,
        senderKind: event.senderKind ?? "user",
        senderThreadId: event.senderThreadId ?? null,
        senderAttemptId: event.senderAttemptId ?? null,
        senderThreadTitle: event.senderThreadTitle ?? null,
        hop: event.hop ?? 0,
        at: event.at ?? Date.now(),
      });
      return;
    case "thread.steer.applied":
      recordAgentMessageInbound(state, {
        threadId: event.threadId,
        projectId: event.projectId ?? null,
        messageId: event.steerId,
        text: event.text ?? null,
        senderKind: event.senderKind ?? "user",
        senderThreadId: event.senderThreadId ?? null,
        senderAttemptId: event.senderAttemptId ?? null,
        senderThreadTitle: event.senderThreadTitle ?? null,
        hop: event.hop ?? 0,
        at: event.at ?? Date.now(),
      });
      return;
    case "thread.agent_message.sent":
      recordAgentMessageSent(state, {
        fromThreadId: event.fromThreadId,
        toThreadId: event.toThreadId,
        fromThreadTitle: event.fromThreadTitle ?? null,
        toThreadTitle: event.toThreadTitle ?? null,
        messageId: event.messageId,
        mode: event.mode,
        outcome: event.outcome,
        at: event.at ?? Date.now(),
      });
      return;
    case "thread.agent_wait.started":
      recordAgentWaitStarted(state, {
        id: event.id ?? `agent-wait-${event.fromThreadId}-${event.targetThreadId}`,
        fromThreadId: event.fromThreadId,
        targetThreadId: event.targetThreadId,
        targetThreadTitle: event.targetThreadTitle ?? null,
        at: event.at ?? Date.now(),
      });
      return;
    case "thread.agent_wait.finished":
      recordAgentWaitFinished(state, {
        id: event.id ?? null,
        fromThreadId: event.fromThreadId,
        targetThreadId: event.targetThreadId,
        targetThreadTitle: event.targetThreadTitle ?? null,
        timedOut: event.timedOut,
        at: event.at ?? Date.now(),
      });
      return;
    case "tammad.connection":
      state.live = { state: event.state, daemon: event.daemon ?? state.live?.daemon ?? null, reason: event.reason ?? null };
      if (event.state === "disconnected") {
        effects.push({ type: "notice", level: "error", message: `Lost the connection to the background service${event.reason ? `: ${event.reason}` : ""}` });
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
    case "shell.quit_prompt":
      effects.push({type: "quit_prompt", count: event.count});
      break;
    case "shell.thread":
      effects.push({type: "thread", id: event.id});
      break;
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
