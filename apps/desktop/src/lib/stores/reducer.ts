/**
 * Pure projection reducer: applies a batch of daemon/shell events to the UI
 * state in place (works on plain objects in tests and on `$state` proxies in
 * the store) and returns UI effects (auto-open, menu, routes) for the shell.
 */
import { obj } from "../ipc/daemon-ops";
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
  type ClonePhase,
  type Milestone,
  type ModelTier,
  type MessageAttachment,
  type OrcItem,
  type PolicyChange,
  type PreviewState,
  type Project,
  type ProviderAccount,
  type QuotaState,
  type RepoHygieneState,
  type CommitPushState,
  type RunCompletionItem,
  type SenderKind,
  type SimulatorState,
  type StoredEvent,
  type SubThread,
  type TaskItem,
  type TurnDiff,
  type WorkflowRunState,
} from "../ipc/types";
import type { AnnounceFamily } from "../a11y/announcer.svelte";
import type { Checkpoint } from "../inspect/pr";
import {
  DEFAULT_REMOTE_TRANSPORT_SETTINGS,
  type DeviceStatus,
  type PairedDevice,
  type PendingPairingRequest,
  type RemoteRouteKind,
  type RemoteStatus,
  type RemoteTransportSettings,
} from "../devices/model";
import type { ContextWindow } from "../usage/limits";
import type { UsageRecord } from "../usage/model";
import {
  defaultFastDecisionSettings,
  type DecisionEvaluationRecord,
  type FastDecisionSettings,
} from "../decisions/fast-decisions";
import { applyStoredEvents, syncQuotaPill } from "./projection";
import { connectionReason } from "../welcome/start-error";

/** Renderer-side caps; older history pages in from the daemon on demand. */
export const MAX_THREAD_ITEMS = 10_000;
export const MAX_SUBTHREAD_LINES = 5_000;
/** Usage history rows kept in memory (~90 days of turns). */
export const MAX_USAGE_RECORDS = 50_000;
export const MAX_CHECKPOINTS = 500;
export const MAX_POLICY_HISTORY = 200;
export const MAX_DECISION_EVALUATIONS = 100;

export type RightTab = "overview" | "lawh" | "browser" | "simulator" | "diff";

export type Effect =
  | { type: "limits.read" }
  | { type: "limits.check"; id: string }
  | { type: "attention"; tab: RightTab }
  | { type: "quit_prompt"; count: number | null }
  | { type: "thread"; id: string }
  | { type: "project-drop"; tokens: string[] }
  | { type: "clone-progress"; requestId: string; phase: ClonePhase; percent: number | null }
  | { type: "menu"; action: MenuAction }
  | { type: "route"; route: DeepLinkRoute; requiresConfirmation: boolean }
  | { type: "notice"; level: "info" | "error"; message: string }
  /** Quiet notice when a sandboxed package install succeeded but blocked optional site(s). */
  | { type: "install_hosts.optional_blocked"; count: number }
  /** A committed dial change (drives the mid-run policy toast + announcements). */
  | { type: "policy"; change: PolicyChange }
  /** An engine-state transition for the 3-verbosity screen-reader announcer (D6-6). */
  | { type: "announce"; family: AnnounceFamily; params: Record<string, string | number> }
  /** A phone submitted a pairing request (`DEVICE.PAIRING.REQUESTED`); hydrate SAS via `device.pair.pending`. */
  | { type: "device_pairing_requested"; requestId: string; deviceId: string }
  /** A Lawh Reading Room decision changed in the daemon; refresh from `lawh.decisions`. */
  | { type: "lawh.refresh" }
  /** Test command cards arrived whose commands stay out of events: load their workflows' pending tasks (`task.inbox`). */
  | { type: "tasks.refresh"; workflowIds: string[] }
  | { type: "tasks.refreshEscalations"; workflowIds: string[] }
  /** A requirements run changed: reload the open runs (and the thread's card). */
  | { type: "requirements.refresh"; projectId: string }
  /** A debug or coding run changed: reload the runs (and the thread's cards). */
  | { type: "devruns.refresh"; projectId: string }
  | { type: "chatQueue.refresh"; projectId: string }
  /** A Tamma AI run announced a human wait (`tamma_ai.waiting`): fetch open waits immediately. */
  | { type: "brain.waits.refresh" }
  /** A metadata-only peer event arrived; hydrate message text via `orc_peer_messages`. */
  | { type: "peer.hydrate"; projectId: string }
  /** A signed-in account was appended as the last fallback of saved roles: say so once, refresh Roles. */
  | { type: "roles.appended" };

export interface DaemonState {
  lifecycle: LifecycleState;
  projects: Project[];
  activeProjectId: string | null;
  threads: Record<string, OrcItem[]>;
  /** The files this window sent, in full, by the message's command id: events carry a preview. */
  sentFiles: Record<string, MessageAttachment[]>;
  subThreads: SubThread[];
  /** Projected local workflow runs keyed by `workflow_id`. */
  workflowRuns: Record<string, WorkflowRunState>;
  /** Latest repository check per project (`REPO.HYGIENE.RECORDED`, `repo_hygiene_status`). */
  repoHygiene: Record<string, RepoHygieneState>;
  /** Latest agent commit per project (`REPO.COMMIT_PUSH.RECORDED`). */
  commitPush: Record<string, CommitPushState>;
  /** The latest repository search a start answered for, per project (`project_repos_discover`). */
  repoDiscovery: Record<string, RepoDiscoveryState>;
  /** Why this computer cannot search for repositories, from the last search's answer. */
  repoSearchOff: RepoSearchOff;
  /**
   * Per project, the repository searches kept until the search arrives (their `held_ids`): each
   * starts by itself then, or is cancelled. Cleared when the search's run starts.
   */
  repoSearchHeld: Record<string, string[]>;
  /**
   * Bumped per project on each `PROJECT.JEV_REASONING.CHANGED`, so an open Settings page reads
   * the switch again (it never trusts the event's value: the daemon's answer is the truth).
   */
  jevReasoningRevision: Record<string, number>;
  /** Bumped on every `WORKTREE.SETUP.RESULT` so open thread notices reload `worktree.list`. */
  worktreeSetupRevision: number;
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
  localMergeBases: Record<string, string>;
  steerReceipts: Record<string, { reply?: string }>;
  checkpoints: Checkpoint[];
  context: ContextWindow | null;
  /** D4 action-catalog thresholds (empty until the read model reports them). */
  actionCatalog: ActionClassThreshold[];
  /** Audited dial changes (`POLICY.AUTONOMY.CHANGED`), newest last. */
  policyHistory: PolicyChange[];
  /** Latest completion-check verdict per workflow id (`WORKFLOW.COMPLETION.CHECKED`). */
  completions: Record<string, RunCompletionItem>;
  /** Unread agent-sent message IDs keyed by target thread/project ID. */
  unreadAgentMessages: Record<string, string[]>;
  /** Known thread titles learned from events or RPC lookups, keyed by thread ID. */
  threadTitles: Record<string, string>;
  /** Local catalog settings under `agents.messaging` (`config.set_local`). */
  agentMessaging: AgentMessagingSettings;
  /** Daemon-wide fast decision settings (`decisions.consent`, `decisions.P1`..`P7`). */
  fastDecisions: FastDecisionSettings;
  /** Whether a TypeSafe key is saved in the OS keychain (`null` until checked; never holds the key). */
  fastDecisionKeyPresent: boolean | null;
  /** Trailing 4 characters of a saved TypeSafe key, when available (never holds the full key). */
  fastDecisionKeyLast4: string | null;
  /** Recent local decision evaluations (`DECISION.EVALUATE.COMPLETED`), chronological. */
  decisionEvaluations: DecisionEvaluationRecord[];
  /** Epic D7 paired mobile devices projected from `device.list` and `DEVICE.*` events. */
  pairedDevices: PairedDevice[];
  /** Pending mobile pairing requests (`device.pair.pending` + `DEVICE.PAIRING.*`). */
  pendingPairings: PendingPairingRequest[];
  /** Host Saqr/remote transport status (`remote.status` / `saqr.status` + `REMOTE.*`). */
  remoteStatus: RemoteStatus | null;
  /** Local catalog settings under `remote.lan` / `remote.relay` (`config.set_local`). */
  remoteSettings: RemoteTransportSettings;
  /** Monotonic bump whenever a `DEVICE.*` or `REMOTE.*` event updates mobile state. */
  deviceSyncVersion: number;
  /** Live tammad link (null before discovery). */
  /** `code` is the stable `START.*` code for `reason`, when the host sent one. */
  live: { state: LiveConnectionState; daemon: DaemonInfo | null; reason: string | null; code?: string | null } | null;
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
    sentFiles: {},
    subThreads: [],
    workflowRuns: {},
    repoHygiene: {},
    commitPush: {},
    repoDiscovery: {},
    repoSearchOff: "",
    repoSearchHeld: {},
    jevReasoningRevision: {},
    worktreeSetupRevision: 0,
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
    localMergeBases: {},
    steerReceipts: {},
    checkpoints: [],
    context: null,
    actionCatalog: [],
    policyHistory: [],
    completions: {},
    unreadAgentMessages: {},
    threadTitles: {},
    agentMessaging: { ...DEFAULT_AGENT_MESSAGING_SETTINGS },
    fastDecisions: defaultFastDecisionSettings(),
    fastDecisionKeyPresent: null,
    fastDecisionKeyLast4: null,
    decisionEvaluations: [],
    pairedDevices: [],
    pendingPairings: [],
    remoteStatus: null,
    remoteSettings: { ...DEFAULT_REMOTE_TRANSPORT_SETTINGS },
    deviceSyncVersion: 0,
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
  if (!state.threads[projectId]) state.threads[projectId] = [];
  return state.threads[projectId];
}

/** A start card still waiting on the person ("Approve and start"). */
function pendingStart(item: OrcItem | undefined): boolean {
  return item?.kind === "activity" && item.proposalId != null;
}

/**
 * Adds a new row to a chat timeline. A start card still waiting on the person stays below the
 * latest message: the daemon records the card (`ORC.TOOL.APPROVAL_REQUIRED`) inside the turn,
 * before the reply that asks about it (`ORC.MESSAGE.APPENDED`), so a newer message goes above
 * any waiting start cards at the end. Any other new row (another card, a note) is newer than
 * the card and goes last. Live and replayed events place rows the same way.
 */
export function placeNewRow(thread: OrcItem[], item: OrcItem): void {
  let at = thread.length;
  if (item.kind === "message") {
    while (at > 0 && pendingStart(thread[at - 1])) at -= 1;
  }
  thread.splice(at, 0, item);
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

/** [`upsertById`] for a chat timeline: a new row is placed by [`placeNewRow`]. */
function upsertThreadRow(thread: OrcItem[], item: OrcItem): void {
  const i = thread.findIndex((x) => x.id === item.id);
  if (i >= 0) thread[i] = item;
  else placeNewRow(thread, item);
}

/** Append one audited dial change (idempotent by id) and apply the committed value. */
export function recordPolicyChange(state: DaemonState, change: PolicyChange, effects: Effect[]): void {
  if (state.policyHistory.some((c) => c.id === change.id)) return;
  state.policyHistory.push(change);
  capTail(state.policyHistory, MAX_POLICY_HISTORY);
  state.autonomy = change.new;
  if (change.old === null || change.old !== change.new) {
    effects.push({ type: "policy", change });
  }
}

/**
 * Records a repository check from a `REPO.HYGIENE.RECORDED` payload or a `repo_hygiene_status`
 * answer. Both carry an outcome and counts only.
 */
export function recordRepoHygiene(state: DaemonState, projectId: string, raw: Record<string, unknown>): void {
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
  const counts = (typeof raw["counts"] === "object" && raw["counts"] !== null ? raw["counts"] : raw) as Record<string, unknown>;
  const st = raw["state"];
  const outcome = st === "running" ? "running" : st === "failed" ? "failed" : st === "waiting" ? "needs-you" : raw["outcome"];
  if (typeof outcome !== "string" || !outcome) return;
  const wf = raw["workflow_id"] ?? raw["workflowId"];
  state.repoHygiene[projectId] = {
    outcome,
    secret: num(counts["secret"]),
    generated: num(counts["generated"]),
    local: num(counts["local"]),
    trackedSecret: num(raw["trackedSecret"] ?? raw["tracked_secret"]),
    secretToReplace: num(raw["secretToReplace"] ?? raw["secret_to_replace"]),
    rulesAdded: num(raw["rulesAdded"] ?? raw["rules_added"]),
    filesUntracked: num(raw["filesUntracked"] ?? raw["files_untracked"]),
    workflowId: st === "waiting" && typeof wf === "string" ? wf : null,
  };
}

/** A repository search's run, the status its start answered with, and whether a step failed. */
export type RepoDiscoveryState = { workflowId: string; status: string; failed: boolean };

/**
 * Why a search cannot run: the store has no such flow ("unavailable"), it did not load
 * ("disabled"), the store turned it off ("turned_off"), or the flows it starts nest too deep
 * ("too_deep"). About the computer, so it holds for every project. A search whose flow is still
 * coming is not refused: it is kept ([`DaemonState.repoSearchHeld`]).
 */
export type RepoSearchOff = "" | "unavailable" | "disabled" | "turned_off" | "too_deep";

/** The reasons `workflow.shared.run` gives when there is no flow to start. */
const SEARCH_OFF: Record<string, RepoSearchOff> = {
  flow_unavailable: "unavailable",
  flow_turned_off: "turned_off",
  flow_too_deep: "too_deep",
};

/** The flow Desktop starts to look for a project's repositories. */
export const REPOS_DISCOVER_FLOW = "project.repos.discover";

/**
 * Records the run a `project_repos_discover` answer names (started, joined or recent), and
 * whether this computer can search at all. An answer that names no run leaves the last one.
 */
export function recordRepoDiscovery(state: DaemonState, projectId: string, raw: Record<string, unknown>): void {
  const held = raw["held"] === true && Array.isArray(raw["held_ids"])
    ? raw["held_ids"].filter((id): id is string => typeof id === "string")
    : [];
  if (held.length) state.repoSearchHeld[projectId] = held;
  else delete state.repoSearchHeld[projectId];
  state.repoSearchOff = held.length ? "" : (typeof raw["reason"] === "string" && SEARCH_OFF[raw["reason"]]) || "";
  const workflowId = raw["workflow_id"];
  const status = raw["status"];
  if (typeof workflowId !== "string" || typeof status !== "string") return;
  // Each step's counts (`steps`): the answer never carries a step's own output.
  const failed = Object.values(obj(raw["steps"])).some((step) => obj(step)["outcome"] === "failed");
  state.repoDiscovery[projectId] = { workflowId, status, failed };
}

/**
 * Whether the project's latest repository search is still going ("running", also when it was
 * escalated) or waits on the person ("waiting"). The run's own events win over the start's answer,
 * so the line clears when the run ends.
 */
export function repoDiscoveryPending(state: DaemonState, projectId: string): "" | "waiting" | "running" {
  const found = state.repoDiscovery[projectId];
  if (!found) return "";
  const status = state.workflowRuns[found.workflowId]?.status ?? found.status;
  if (status === "waiting") return "waiting";
  return status === "running" || status === "escalated" ? "running" : "";
}

/**
 * How the project's latest repository search ended: "done" when it looked through the project,
 * "failed" when it could not, "" when none has ended since the app started. Only "done" lets an
 * empty list mean that there are no repositories.
 */
export function repoSearchEnd(state: DaemonState, projectId: string): "" | "done" | "failed" {
  const found = state.repoDiscovery[projectId];
  if (!found || repoDiscoveryPending(state, projectId)) return "";
  const status = state.workflowRuns[found.workflowId]?.status ?? found.status;
  return status === "completed" && !found.failed ? "done" : "failed";
}

/**
 * Records an agent's commit from a `REPO.COMMIT_PUSH.RECORDED` payload: an outcome and counts,
 * never file names or the commit message. A later record of an older run never replaces a newer one.
 */
export function recordCommitPush(state: DaemonState, projectId: string, raw: Record<string, unknown>): void {
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
  const outcome = raw["outcome"];
  const wf = raw["workflowId"] ?? raw["workflow_id"];
  if (typeof outcome !== "string" || !outcome || typeof wf !== "string") return;
  const current = state.commitPush[projectId];
  if (current && current.workflowId > wf) return;
  state.commitPush[projectId] = {
    outcome,
    workflowId: wf,
    secret: num(raw["secret"]),
    files: num(raw["files"]),
    push: raw["push"] === true,
  };
}

export function rememberThreadTitle(state: DaemonState, threadId: string | null | undefined, title: string | null | undefined): void {
  if (threadId && title && title.trim().length > 0) state.threadTitles[threadId] = title.trim();
}

function addUnread(state: DaemonState, key: string, messageId: string): void {
  if (!key || key === state.activeProjectId) return;
  if (!state.unreadAgentMessages[key]) state.unreadAgentMessages[key] = [];
  const list = state.unreadAgentMessages[key];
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
    if (row?.kind !== "agent_wait") continue;
    const matches = input.id
      ? row.id === input.id
      : row.targetThreadId === input.targetThreadId && row.status === "waiting";
    if (matches) {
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

export interface DevicePairingRequestedInput {
  requestId: string;
  deviceId: string;
  label: string;
  platform: string;
  jktPrefix: string;
  sas?: string | null;
  expiresAt?: number | null;
  requestedAt: number;
}

export function recordDevicePairingRequested(state: DaemonState, input: DevicePairingRequestedInput, effects: Effect[]): void {
  const existing = state.pendingPairings.find((p) => p.requestId === input.requestId);
  if (existing) {
    existing.label = input.label || existing.label;
    existing.platform = input.platform || existing.platform;
    existing.jktPrefix = input.jktPrefix || existing.jktPrefix;
    if (input.sas) existing.sas = input.sas;
    if (input.expiresAt !== undefined && input.expiresAt !== null) existing.expiresAt = input.expiresAt;
  } else {
    state.pendingPairings.push({
      requestId: input.requestId,
      deviceId: input.deviceId,
      label: input.label,
      platform: input.platform,
      jktPrefix: input.jktPrefix,
      sas: input.sas ?? null,
      expiresAt: input.expiresAt ?? null,
      requestedAt: input.requestedAt,
    });
  }
  state.deviceSyncVersion += 1;
  effects.push({ type: "device_pairing_requested", requestId: input.requestId, deviceId: input.deviceId });
}

export interface DevicePairingApprovedInput {
  deviceId: string;
  label: string;
  platform: string;
  jkt: string;
  noiseFingerprint: string;
  generation: number;
  approvedAt: number;
}

export function recordDevicePairingApproved(state: DaemonState, input: DevicePairingApprovedInput): void {
  state.pendingPairings = state.pendingPairings.filter((p) => p.deviceId !== input.deviceId);
  const existing = state.pairedDevices.find((d) => d.deviceId === input.deviceId);
  if (existing) {
    existing.label = input.label || existing.label;
    existing.platform = input.platform || existing.platform;
    existing.jkt = input.jkt || existing.jkt;
    existing.noiseFingerprint = input.noiseFingerprint || existing.noiseFingerprint;
    existing.generation = Math.max(existing.generation, input.generation);
    existing.status = "active";
    existing.approvedAt = input.approvedAt || existing.approvedAt;
    existing.revokedAt = null;
    existing.repairRequired = false;
    existing.pushEnabled = true;
  } else {
    state.pairedDevices.push({
      deviceId: input.deviceId,
      label: input.label,
      platform: input.platform,
      jkt: input.jkt,
      noiseFingerprint: input.noiseFingerprint,
      generation: input.generation,
      status: "active",
      approvedAt: input.approvedAt,
      revokedAt: null,
      lastSeenAt: null,
      envelopeEpoch: 1,
      pushEnabled: true,
      repairRequired: false,
      activeSessions: 0,
    });
  }
  state.deviceSyncVersion += 1;
}

export function recordDevicePairingRemoved(state: DaemonState, requestId: string | null, deviceId: string | null): void {
  state.pendingPairings = state.pendingPairings.filter((p) => {
    if (requestId && p.requestId === requestId) return false;
    if (!requestId && deviceId && p.deviceId === deviceId) return false;
    return true;
  });
  state.deviceSyncVersion += 1;
}

export function recordDeviceSessionStarted(state: DaemonState, deviceId: string, lastSessionAt: number, generation: number | null): void {
  const existing = state.pairedDevices.find((d) => d.deviceId === deviceId);
  if (existing) {
    existing.lastSeenAt = Math.max(existing.lastSeenAt ?? 0, lastSessionAt);
    existing.activeSessions = Math.max(1, existing.activeSessions);
    if (generation !== null) existing.generation = Math.max(existing.generation, generation);
  }
  state.deviceSyncVersion += 1;
}

export function recordDeviceAccessRevoked(state: DaemonState, deviceId: string, revokedAt: number, generation: number | null): void {
  state.pendingPairings = state.pendingPairings.filter((p) => p.deviceId !== deviceId);
  const existing = state.pairedDevices.find((d) => d.deviceId === deviceId);
  if (existing) {
    existing.status = "revoked";
    existing.revokedAt = revokedAt;
    existing.pushEnabled = false;
    existing.activeSessions = 0;
    if (generation !== null) existing.generation = Math.max(existing.generation, generation);
  }
  state.deviceSyncVersion += 1;
}

export function recordDeviceAccessRestored(state: DaemonState, deviceId: string, status: DeviceStatus, generation: number | null): void {
  const existing = state.pairedDevices.find((d) => d.deviceId === deviceId);
  if (existing) {
    existing.status = status;
    existing.repairRequired = status === "repair_required";
    if (status === "active") existing.revokedAt = null;
    if (generation !== null) existing.generation = Math.max(existing.generation, generation);
  }
  state.deviceSyncVersion += 1;
}

export function recordRemoteRouteSelected(state: DaemonState, kind: RemoteRouteKind | null, generation: number | null): void {
  if (state.remoteStatus) {
    if (kind !== null) state.remoteStatus.activeRoute = kind;
    if (generation !== null) state.remoteStatus.routeGeneration = Math.max(state.remoteStatus.routeGeneration, generation);
  }
  state.deviceSyncVersion += 1;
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
      state.completions = s.completions ?? {};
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
      upsertThreadRow(thread, event.item);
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
      state.live = { state: event.state, daemon: event.daemon ?? state.live?.daemon ?? null, reason: event.reason ?? null, code: event.code ?? null };
      if (event.state === "disconnected") {
        // Catalogue text for a known code, else the scrubbed detail: never the raw reason.
        const why = connectionReason(event.code, event.reason);
        effects.push({ type: "notice", level: "error", message: `Tamma lost its connection${why ? `: ${why}` : ""}` });
      }
      effects.push({ type: "announce", family: "transport", params: { state: event.state } });
      return;
    case "tammad.events":
      applyStoredEvents(state, event.events, event.reset, effects, event.replay ?? event.reset);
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
    case "shell.quit_prompt_closed":
      effects.push({type: "quit_prompt", count: null});
      break;
    case "shell.thread":
      effects.push({type: "thread", id: event.id});
      break;
    case "shell.project_drop":
      effects.push({ type: "project-drop", tokens: event.tokens });
      return;
    case "shell.menu":
      effects.push({ type: "menu", action: event.action });
      return;
    case "shell.clone_progress":
      effects.push({ type: "clone-progress", requestId: event.requestId, phase: event.phase, percent: event.percent });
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
