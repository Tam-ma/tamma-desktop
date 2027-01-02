/**
 * Singleton, app-level multiplexed IPC store (Svelte 5 runes).
 *
 * Anti-leak rule #1: this store owns the ONLY event subscription. Components
 * read reactive projections and call typed commands; they never `listen()`.
 * Incoming events are coalesced by an {@link EventBatcher} (16 ms, widening to
 * 33 ms during bursts) and applied in one pass, so a burst of N events costs
 * one reactive update.
 */
import { normalizeTurnPage, type CallerInfoNotice, type PendingApproval, type TurnStreamEvent } from "../usage/provider-setup";
import { keyStoreReady, parseSecretEnv, parseSecretRequests, type SecretEnvVar, type SecretRequestItem } from "../secrets/secrets";
import type { ConnectionInfo, Transport, Unsubscribe } from "../ipc/transport";
import { toTransportError } from "../ipc/transport";
import type { StudioConfig } from "../config/studio";
import {
  extractRemoteTransportSettings,
  normalizeDeviceList,
  normalizePairingInvitation,
  normalizePeerConnectChallenge,
  normalizePendingList,
  normalizeRemoteStatus,
  sortDevices,
  type PairedDevice,
  type PairingInvitation,
  type PeerConnectChallenge,
  type PendingPairingRequest,
  type RemoteStatus,
  type RemoteTransportSettings,
} from "../devices/model";
import {
  extractFastDecisionSettings,
  toPointPolicyWire,
  type DecisionContextMode,
  type DecisionKeyStatus,
  type DecisionKeyVerifyResult,
  type DecisionKeyVerifyStatus,
  type DecisionPointId,
  type DecisionPointPolicy,
  type FastDecisionSettings,
} from "../decisions/fast-decisions";
import { appendChatTurnEvents, settleCommittedTurn, type ChatStream } from "./chat-stream";
import { approvalRecords } from "./approval-records.svelte";
import { asStudioConfig, attachOpenAskAnswer, decisionOptions, detachOpenAskAnswer, plainDecisionSummary, plainDecisionTitle, pushThread, subThreadWaitsOnApproval, syncProjectDecisions } from "./projection";
import { readEscalation } from "../lawh/escalation";
import { readFailedChecks, readNotDoneOpenWork } from "../workflows/not-done";
import { i18n } from "../i18n/i18n.svelte";
import { builtInLevels } from "../policy/custom-levels";
import { parseActionOverrides, type ActionOverrideEntry } from "../policy/action-overrides";
import { normalizeValidation } from "../config/layers";
import { modelChoices, type ModelChoice } from "../config/settings-routing";
import { TASK_KINDS, parseToml, validateConfig } from "../config/studio";
import { arr, b, n, nOrNull, obj, s, sOrNull, type ChatModelPick, type DaemonOp, type SettingsEntry, type TurnOptions } from "../ipc/daemon-ops";
import { FLOW_TRIGGER, type FlowTrigger } from "../ipc/flow-triggers";
import { normalizeLawhDecision, normalizeLawhDecisionList } from "../lawh/decisions";
import { providerLabel } from "../usage/model";
import { accountLabel, catalogFromAccounts, type CatalogAccount } from "../chat/model-picker";
import type { DraftAttachment } from "../chat/pasted-attachments";
import type { BlockedInstallReason, MessageAttachment } from "../ipc/types";
import {
  AUTONOMY_MAX,
  AUTONOMY_MIN,
  DEFAULT_AGENT_MESSAGING_SETTINGS,
  type ActionClassThreshold,
  type AgentMessagingSettings,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type DaemonEvent,
  type LawhDecision,
  type PolicySurface,
  type Receipt,
  type ReviewKind,
  type SubThread,
} from "../ipc/types";
import { EventBatcher, type BatcherOptions } from "./batcher";
import { parseSecretHookStatus, type SecretHookStatus } from "./secret-hook";
import { startErrorCode, type StartErrorCode } from "../welcome/start-error";
import { clarificationQuestions } from "../lawh/clarification";
import { commandCandidates } from "../lawh/test-command";
import { applyBatch, initialDaemonState, recordRepoDiscovery, recordRepoHygiene, type DaemonState, type Effect } from "./reducer";
import { lawhAccess } from "../lawh/access.svelte";

export type ConnectionPhase = "idle" | "connecting" | "connected" | "error";

/** One message in a project's chat queue (`orc.queue.list`). */
export interface QueuedMessage {
  queueId: string;
  commandId: string | null;
  text: string;
  attachments: string[];
  state: "waiting" | "picked" | "failed" | "interrupted";
  /** Why it was not answered, as the daemon's code. */
  failure: string | null;
  /** The reply that did not finish started a run that is still open. */
  started: boolean;
}

/** Why the waiting messages of a queue wait, and whether they go on without the person. */
export interface QueuePause {
  failure: string;
  resumesItself: boolean;
}

const QUEUE_STATES: readonly QueuedMessage["state"][] = ["waiting", "picked", "failed", "interrupted"];

export function parseQueue(raw: Record<string, unknown>): QueuedMessage[] {
  return arr(raw["items"]).flatMap((value): QueuedMessage[] => {
    const item = obj(value);
    const queueId = sOrNull(item["queue_id"]);
    const state = QUEUE_STATES.find((st) => st === item["state"]);
    if (!queueId || !state) return [];
    return [{
      queueId,
      commandId: sOrNull(item["command_id"]),
      text: s(item["text"]),
      attachments: arr(item["attachments"]).filter((n): n is string => typeof n === "string"),
      state,
      failure: sOrNull(item["failure"]),
      started: item["started"] === true,
    }];
  });
}

export interface ConnectionState {
  phase: ConnectionPhase;
  source: ConnectionInfo["source"] | null;
  native: boolean;
  platform: string | null;
  note: string;
  daemonVersion: string | null;
  capabilities: string[];
  error: string | null;
  /** The transport's error code when `connect()` itself failed. */
  errorCode?: string | null;
  /**
   * For `START.FOLDER_ACCESS` only: the folder the OS refused, for the Start
   * step's message. Kept out of the projected state, events and announcements.
   */
  errorFolder?: string | null;
}

/**
 * The last Retry or Reconnect the person asked for (#241): progress while it
 * runs, then its result, so every surface can show what happened.
 */
export interface RetryState {
  phase: "running" | "connected" | "failed";
  /** The new failure's code when `phase` is `failed`. */
  code: StartErrorCode | null;
  at: number;
}

/** What a Retry / Reconnect press came to; `busy` means one was already running and nothing was done. */
export type RetryOutcome = "connected" | "failed" | "busy";

export type EffectListener = (effect: Effect) => void;

export interface DecisionAnswerResult {
  state: "committed" | "conflict" | "denied" | "unknown";
  settled?: boolean;
  decision?: LawhDecision;
  code?: string;
  reason?: string;
  notice?: string;
}

/**
 * Options of the retired "Who should review this work?" question, for a card left open by an
 * earlier version (mirrors `tasks.rs` `options_for`). Reviews no longer ask.
 */
export const REVIEWER_OPTIONS = [
  { id: "accept", label: "Review it myself", votes: 0, recommended: true },
  { id: "retry", label: "Try again", votes: 0, recommended: false },
  { id: "reject", label: "Cancel", votes: 0, recommended: false },
] as const;

type TaskRefresh = { state?: "pending" | "resolved" | "cancelled" | "all"; workflowId?: string };

/** Waits before each try to load a test command card's commands (three tries). */
const TEST_COMMAND_RETRY_MS = [0, 1_000, 3_000];

export class DaemonStore {
  policyReadError = $state<string | null>(null);
  /** When Tamma dropped saved per-action custom levels (drives a notice until dismissed). */
  customLevelsRemovedAt = $state<string | null>(null);
  /** Every action's built-in level (`built_in_levels` on `governance.dial.get`). */
  builtInLevels = $state<ActionClassThreshold[]>([]);
  /** Active per-account action level settings (`action_overrides` on `governance.dial.get`). */
  actionOverrides = $state<Record<string, ActionOverrideEntry>>({});
  /** Private "Needs you" secret cards (metadata only; values never come back). */
  secretRequests = $state<SecretRequestItem[]>([]);
  /** Cards whose save failed, kept with the message until the person dismisses them. */
  failedSecretRequests = $state<SecretRequestItem[]>([]);
  /** `seenAt`: when this Desktop first saw the ask, for a daemon that does not say when it was asked. */
  approvals = $state<(PendingApproval & { projectId: string; subThreadId: string | null; seenAt?: number })[]>([]);
  /** Survives Reading Room settlement when a card unmounts after answering. */
  decisionNotice = $state<string | null>(null);

  dismissDecisionNotice(): void {
    this.decisionNotice = null;
  }
  chatProvider = $state<string | null>(null);
  /** The account and model the project's chat resolves to when no turn picks one. */
  chatModel = $state<ChatModelPick | null>(null);
  /** Accounts and models the message box can pick from, as `provider.account.list` discovered them. */
  modelCatalog = $state<CatalogAccount[]>([]);
  state = $state<DaemonState>(initialDaemonState());
  connection = $state<ConnectionState>({
    phase: "idle",
    source: null,
    native: false,
    platform: null,
    note: "",
    daemonVersion: null,
    capabilities: [],
    error: null,
    errorCode: null,
    errorFolder: null,
  });
  retry = $state<RetryState | null>(null);

  activeProject = $derived(this.state.projects.find((p) => p.id === this.state.activeProjectId) ?? null);
  activeThread = $derived(this.state.activeProjectId ? (this.state.threads[this.state.activeProjectId] ?? []) : []);
  liveChildren = $state<string[]>([]);
  lastSteerIds = $state<Record<string, string>>({});
  projectSubThreads = $derived(this.state.subThreads.filter(s => s.projectId === this.state.activeProjectId).map(sub => {
    // A tool approval of the sub-thread's own turn, or of a turn its run's current stage waits
    // on (its coding or debug run's, under `{workflow}:coding` / `{workflow}:debug`), waits on you.
    if (subThreadWaitsOnApproval(sub, this.state.workflowRuns, this.approvals)) return { ...sub, status: "waiting" as const };
    if (this.liveChildren.includes(sub.id)) return { ...sub, status: "running" as const };
    return sub;
  }));
  activeSubThreads = $derived(this.projectSubThreads.filter((s) => s.status !== "done"));
  doneSubThreads = $derived(this.projectSubThreads.filter((s) => s.status === "done"));
  registeredProjectCount = $derived(this.state.projects.filter(project => project.registered).length);
  activeProjects = $derived(this.state.projects.filter((p) => !p.scratch && !p.completed));
  completedProjects = $derived(this.state.projects.filter((p) => !p.scratch && p.completed));
  scratch = $derived(this.state.projects.find((p) => p.scratch) ?? null);
  pendingDecisions = $derived(this.state.decisions.filter((d) => d.status === "pending"));
  pendingQuestions = $derived(
    this.state.projects
      .flatMap((p) => p.pendingQuestion ? [{ ...p.pendingQuestion, projectId: p.id, projectName: p.name }] : [])
      .sort((a, b) => a.at - b.at),
  );
  pendingCount = $derived(this.pendingDecisions.length + this.approvals.length + this.pendingQuestions.length);
  activeAccount = $derived(this.state.accounts.find((a) => a.status === "active") ?? null);
  pendingProposals = $derived(this.state.proposals.filter((p) => p.status === "pending"));
  /** Latest turn-scoped diff for the active project. */
  activeDiff = $derived(
    this.state.diffs.filter((d) => d.projectId === this.state.activeProjectId).reduce<(typeof this.state.diffs)[number] | null>((a, d) => (!a || d.at > a.at ? d : a), null),
  );
  /** True when attached to a real tammad. */
  isLive = $derived(this.connection.phase === "connected" && this.state.live?.state === "connected");
  /**
   * True when Desktop attached to a CLI-started daemon without a Desktop capability session:
   * reads work, but settings and governance approvals require restarting Tamma owned by Desktop.
   */
  needsDesktopRestart = $derived(
    this.isLive && this.state.live?.daemon?.userSessionVerified === false,
  );
  restartingDaemon = $state(false);
  restartConfirmCount = $state<number | null>(null);
  restartError = $state<string | null>(null);
  activeDevices = $derived(sortDevices(this.state.pairedDevices).filter((d) => d.status !== "revoked"));
  revokedDevices = $derived(sortDevices(this.state.pairedDevices).filter((d) => d.status === "revoked"));
  pendingPairingCount = $derived(this.state.pendingPairings.length);

  chatProjectId = $derived(this.state.activeProjectId ?? (this.isLive ? "default" : null));

  /** Preview the same history revision as the corresponding review in the conversation. */
  reviewVersion(projectId: string, workflowId: string, kind: ReviewKind): string {
    const row = this.state.threads[projectId]?.find((item) =>
      item.kind === "review" && item.workflowId === workflowId && item.reviewKind === kind,
    );
    return row?.kind === "review" ? row.version : "";
  }

  private transport: Transport | null = null;
  private unsubscribe: Unsubscribe | null = null;
  private starting: Promise<void> | null = null;
  /**
   * Bumped by every `start()` and `stop()`. A start that finds the epoch moved
   * after an await was superseded: it drops what it got (closing its
   * transport, undoing its subscription) and writes nothing, so the newer
   * transport wins and there is never a second subscription.
   */
  private epoch = 0;
  /** Set while `retryConnection` tears down and restarts, so its own `stop()` keeps the running state. */
  private retryingNow = false;
  private retrySeq = 0;
  /** Latest loadChatProvider request; an older reply (e.g. for the previous project) is dropped. */
  private chatProviderSeq = 0;
  private fastDecisionWriteQueue: Promise<unknown> = Promise.resolve();
  private batcher: EventBatcher<DaemonEvent>;
  private listeners = new Set<EffectListener>();
  /** Number of live transport subscriptions; must never exceed 1. */
  subscriptionCount = 0;

  constructor(batcherOptions: BatcherOptions = {}) {
    this.batcher = new EventBatcher<DaemonEvent>((batch) => this.flush(batch), batcherOptions);
  }

  get batchStats() {
    return this.batcher.stats;
  }

  /** Idempotent: repeated calls share one connection and one subscription. */
  start(transport: Transport): Promise<void> {
    if (this.starting) return this.starting;
    const epoch = ++this.epoch;
    const stale = () => epoch !== this.epoch;
    /** Close a superseded transport unless the newer start reuses the same one. */
    const drop = () => {
      if (this.transport !== transport) transport.close();
    };
    this.transport = transport;
    this.connection.phase = "connecting";
    this.starting = (async () => {
      try {
        const info = await transport.connect();
        if (stale()) return drop();
        if (info.experimental) i18n.setExperimental(info.experimental);
        this.connection.source = info.source;
        this.connection.native = info.native;
        this.connection.platform = info.platform ?? null;
        this.connection.note = info.note;
        this.connection.errorFolder = info.daemonStatus?.connected ? null : (info.daemonStatus?.errorFolder ?? null);
        // Lifecycle events emitted during connect precede our subscription.
        if (info.daemonStatus) this.state.lifecycle = info.daemonStatus.lifecycle;
        this.state.live = info.daemonStatus?.connected
          ? { state: "connected", daemon: info.daemonStatus.daemon, reason: null }
          : info.daemonStatus || info.handshake.outcome === "rejected"
            ? { state: "disconnected", daemon: null, reason: info.daemonStatus?.reason ?? info.note, code: info.daemonStatus?.errorCode ?? null }
            : null;
        if (info.handshake.outcome === "accepted") {
          this.connection.daemonVersion = info.handshake.daemon.version;
          this.connection.capabilities = info.handshake.capabilities;
        }
        const unsubscribe = await transport.subscribe((e) => this.batcher.push(e));
        if (stale()) {
          unsubscribe();
          return drop();
        }
        this.unsubscribe = unsubscribe;
        this.subscriptionCount += 1;
        this.connection.phase = "connected";
        this.openActiveProject();
        const features = info.daemonStatus?.connected ? (info.daemonStatus.daemon?.features ?? []) : [];
        if (features.includes("workflows")) {
          await this.readAutonomy().catch(e => { this.policyReadError = toTransportError(e).message; });
          if (stale()) return;
          void this.refreshTasks().catch(() => {});
        }
        if (info.daemonStatus?.connected) void this.refreshSecretRequests().catch(() => {});
        if (features.includes("providers")) {
          void this.loadChatProvider();
        }
      } catch (e) {
        if (stale()) return drop();
        const err = toTransportError(e);
        this.connection.phase = "error";
        this.connection.error = err.message;
        this.connection.errorCode = err.code;
      }
    })();
    return this.starting;
  }

  /** Re-run discovery (e.g. tammad was started after the UI). Keeps one subscription. */
  async reconnect(transport: Transport): Promise<void> {
    this.stop();
    this.connection.error = null;
    this.connection.errorCode = null;
    this.connection.errorFolder = null;
    await this.start(transport);
  }

  /**
   * Retry / Reconnect as the person sees it, for every surface at once
   * (`retry` is the one result the Start step and the title bar both show):
   * records progress, reconnects, then records the result (connected, or the
   * new failure's code). A press while one is running does nothing and
   * resolves `busy`, so the caller announces nothing. A result that was
   * cleared meanwhile (stop, restart) is not written back.
   */
  async retryConnection(transport: Transport): Promise<RetryOutcome> {
    if (this.retry?.phase === "running") return "busy";
    // `retry` is reactive state (a proxy), so the press is told apart by number, not identity.
    const seq = ++this.retrySeq;
    this.retry = { phase: "running", code: null, at: Date.now() };
    // Only the synchronous `stop()` at the head of `reconnect` keeps the running
    // state; a `stop()` from elsewhere while connecting still clears it.
    this.retryingNow = true;
    let pending: Promise<void>;
    try {
      pending = this.reconnect(transport);
    } finally {
      this.retryingNow = false;
    }
    try {
      await pending;
    } catch {
      // `start` records its own failure; the result below reads it.
    }
    const ok = this.isLive;
    const code = ok ? null : (startErrorCode(this.connection, this.state.live) ?? "START.UNKNOWN");
    if (this.retrySeq === seq && this.retry?.phase === "running") this.retry = { phase: ok ? "connected" : "failed", code, at: Date.now() };
    return ok ? "connected" : "failed";
  }

  /**
   * Gracefully stops a CLI-started daemon (prompting first when active work is running) and
   * relaunches it owned by Tamma Desktop with a fresh capability session.
   */
  async restartOwnedDaemon(confirmed = false): Promise<boolean> {
    if (this.restartingDaemon) return false;
    this.restartingDaemon = true;
    this.restartError = null;
    this.retry = null;
    try {
      const res = await this.request("daemon_restart", { confirmed });
      if (res.outcome === "needs_confirm") {
        this.restartConfirmCount = res.activeCount;
        return false;
      }
      this.restartConfirmCount = null;
      this.state.live = { state: "connected", daemon: res.daemon, reason: null };
      const features = res.daemon.features ?? [];
      if (features.includes("workflows")) {
        await this.readAutonomy().catch(() => {});
        void this.refreshTasks().catch(() => {});
      }
      return true;
    } catch (e) {
      this.restartError = toTransportError(e).message;
      return false;
    } finally {
      this.restartingDaemon = false;
    }
  }

  cancelRestartPrompt(): void {
    this.restartConfirmCount = null;
    this.restartError = null;
  }

  stop(): void {
    this.epoch += 1;
    // A chat-provider reply still in flight belongs to the ended session: it is dropped.
    this.chatProviderSeq += 1;
    if (!this.retryingNow) this.retry = null;
    // Events still buffered are applied without a transport: nothing they ask for is read
    // into a session that has ended.
    if (this.unsubscribe) {
      this.unsubscribe();
      this.subscriptionCount -= 1;
    }
    this.unsubscribe = null;
    const transport = this.transport;
    this.transport = null;
    this.batcher.drain();
    transport?.close();
    for (const load of this.testCommandLoads.values()) load.cancel();
    this.testCommandLoads.clear();
    this.taskRefreshes.clear();
    this.starting = null;
    this.liveChildren = [];
    this.approvals = [];
    this.restartingDaemon = false;
    this.restartConfirmCount = null;
    this.restartError = null;
    this.connection.phase = "idle";
  }

  /**
   * A connection change after a Retry finished makes its result stale: a
   * failure once the connection is back, a success once it is lost again.
   * A running retry is left alone; it writes its own result.
   */
  private settleRetry(batch: DaemonEvent[]): void {
    const retry = this.retry;
    if (!retry || retry.phase === "running") return;
    for (const item of batch) {
      if (item.kind !== "tammad.connection") continue;
      if (retry.phase === "failed" ? item.state === "connected" : item.state !== "connected") {
        this.retry = null;
        return;
      }
    }
  }

  /** Apply everything queued immediately (tests, teardown). */
  flushNow(): void {
    this.batcher.drain();
  }

  onEffect(listener: EffectListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private flush(batch: DaemonEvent[]): void {
    const effects = applyBatch(this.state, batch);
    this.openActiveProject();
    let secretsChanged = false;
    this.settleRetry(batch);
    for (const item of batch) {
      if (item.kind !== "tammad.events") continue;
      for (const ev of item.events) {
        if (ev.type.startsWith("SECRET.")) secretsChanged = true;
        if (ev.type !== "ORC.MESSAGE.APPENDED") continue;
        const payload = ev.payload && typeof ev.payload === "object" ? (ev.payload as Record<string, unknown>) : null;
        const projectId = typeof payload?.["projectId"] === "string" ? payload["projectId"] : null;
        const text = typeof payload?.["text"] === "string" ? payload["text"] : "";
        if (!projectId || !this.chatStreams[projectId]) continue;
        const { preserve, next } = settleCommittedTurn(
          projectId,
          this.chatStreams[projectId],
          this.chatSessions[projectId],
          text,
        );
        if (preserve.length) {
          const thread = (this.state.threads[projectId] ??= []);
          const idx = thread.findIndex((row) => row.id === ev.event_id);
          const fresh = preserve.filter((row) => !thread.some((existing) => existing.id === row.id));
          if (fresh.length) {
            if (idx >= 0) thread.splice(idx, 0, ...fresh);
            else thread.push(...fresh);
          }
        }
        if (next) this.chatStreams[projectId] = next;
        else delete this.chatStreams[projectId];
      }
    }
    let hydratePending = false;
    let refreshLawh = false;
    const testCommandWorkflows = new Set<string>();
    const escalationWorkflows = new Set<string>();
    const hydratePeerProjects = new Set<string>();
    for (const effect of effects) {
      if (effect.type === "device_pairing_requested") hydratePending = true;
      if (effect.type === "lawh.refresh") refreshLawh = true;
      if (effect.type === "tasks.refresh") for (const id of effect.workflowIds) testCommandWorkflows.add(id);
      if (effect.type === "tasks.refreshEscalations") for (const id of effect.workflowIds) escalationWorkflows.add(id);
      if (effect.type === "peer.hydrate") hydratePeerProjects.add(effect.projectId);
      for (const l of this.listeners) l(effect);
    }
    if (hydratePending && this.transport) {
      // Event-triggered single RPC to obtain the 4-char SAS and expiry (omitted from content-free DCB events).
      void this.loadPendingPairings().catch(() => {
        // Keep the pending shell row if the RPC transiently fails.
      });
    }
    if (refreshLawh && this.transport) void this.refreshDecisions().catch(() => {});
    if (this.transport) for (const id of testCommandWorkflows) void this.loadTestCommandCandidates(id);
    if (this.transport) for (const workflowId of escalationWorkflows) {
      if (!testCommandWorkflows.has(workflowId)) void this.refreshTasks({ state: "pending", workflowId }).catch(() => {});
    }
    if (hydratePeerProjects.size > 0 && this.transport) {
      for (const projectId of hydratePeerProjects) {
        void this.hydratePeerMessages(projectId).catch(() => {});
      }
    }
    if (secretsChanged && this.transport) void this.refreshSecretRequests().catch(() => {});
  }

  // ---------------------------------------------------------------- commands

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    if (!this.transport) throw new Error("daemon store is not started");
    return this.transport.request(command, args);
  }

  projectSelectSeq = $state(0);

  selectProject(projectId: string): void {
    if (this.state.projects.some((p) => p.id === projectId)) {
      const changed = this.state.activeProjectId !== projectId;
      this.state.activeProjectId = projectId;
      this.projectSelectSeq += 1;
      this.markAgentMessagesRead(projectId);
      // Each project can chat with its own model, so the composer's label follows it.
      if (changed && this.isLive) this.openProject(projectId);
    }
  }

  /** The projects opened since the app started: a reconnect replays them and opens none again. */
  private opened = new Set<string>();

  /** What opening a project does. The daemon's own rules decide what really runs. */
  private openProject(projectId: string): void {
    this.opened.add(projectId);
    void this.loadChatProvider();
    void this.checkRepository(projectId, "project-opened").catch(() => {});
    void this.discoverRepositories(projectId).catch(() => {});
  }

  /**
   * Opens the project that is active without anyone selecting it: at startup the daemon's events
   * name it. Once per project while the app runs. A project not known to be registered yet waits
   * for the event that says so.
   */
  private openActiveProject(): void {
    const project = this.activeProject;
    if (!this.isLive || !project?.registered || project.scratch || this.opened.has(project.id)) return;
    this.openProject(project.id);
  }

  /**
   * Runs the shared flow that finds the project's repositories; the flow skips it after a recent
   * run. The run it names is kept, so the project's repository list shows a search still going.
   */
  async discoverRepositories(projectId: string): Promise<void> {
    const project = this.state.projects.find((p) => p.id === projectId);
    if (!project?.registered || project.scratch) return;
    await this.searchRepositories(projectId, FLOW_TRIGGER.projectOpened);
  }

  /**
   * Starts the search and keeps what its answer says: the run it names, or why this computer
   * cannot search. A search that is off answers `null`; any other error is the caller's.
   */
  async searchRepositories(projectId: string, trigger: FlowTrigger): Promise<Record<string, unknown> | null> {
    try {
      const reply = obj(await this.call({ op: "project_repos_discover", project_id: projectId, trigger }));
      recordRepoDiscovery(this.state, projectId, reply);
      return reply;
    } catch (e) {
      if (toTransportError(e).code !== "WORKFLOW.SHARED_FLOW.DISABLED") throw e;
      this.state.repoSearchOff = "disabled";
      return null;
    }
  }

  /**
   * Cancels the project's repository searches kept until the search arrives: none of them runs.
   * One that started meanwhile is not cancelled; its run shows as going.
   */
  async cancelHeldSearch(projectId: string): Promise<void> {
    for (const id of this.state.repoSearchHeld[projectId] ?? []) {
      try {
        await this.call({ op: "held_flow_start_cancel", workflow_id: id });
      } catch (e) {
        const code = toTransportError(e).code;
        // Already started, or gone: nothing kept is left to cancel.
        if (code !== "WORKFLOW.HELD_START.STARTED" && code !== "WORKFLOW.HELD_START.GONE") throw e;
      }
    }
    delete this.state.repoSearchHeld[projectId];
  }

  /** Runs the repository check (`project-opened` is skipped after a recent run). */
  async checkRepository(projectId: string, trigger: "project-opened" | "chat-request"): Promise<void> {
    const project = this.state.projects.find((p) => p.id === projectId);
    if (!project?.registered || project.scratch) return;
    recordRepoHygiene(this.state, projectId, obj(await this.call({ op: "repo_hygiene_run", project_id: projectId, trigger })));
  }

  /** The person replaced the secrets that were in git; checks again. */
  async markSecretsReplaced(projectId: string): Promise<void> {
    recordRepoHygiene(this.state, projectId, obj(await this.call({ op: "repo_hygiene_replaced", project_id: projectId })));
  }

  /** Loads the latest repository check for a project. */
  async loadRepoHygiene(projectId: string): Promise<void> {
    recordRepoHygiene(this.state, projectId, obj(await this.call({ op: "repo_hygiene_status", project_id: projectId })));
  }

  /** Hydrates non-secret peer message text and replies omitted from metadata-only DCB events. */
  async hydratePeerMessages(projectId: string): Promise<void> {
    if (!this.isLive) return;
    const raw = obj(await this.call({ op: "orc_peer_messages", project_id: projectId, limit: 100 }));
    const thread = this.state.threads[projectId];
    if (!thread) return;
    for (const entry of arr(raw["messages"])) {
      const m = obj(entry);
      const messageId = sOrNull(m["message_id"]);
      const direction = sOrNull(m["direction"]);
      if (!messageId || (direction !== "inbound" && direction !== "outbound")) continue;
      const item = thread.find(
        (x) => x.kind === "peer_message" && x.id === `peer-${direction}-${messageId}`,
      );
      if (item && item.kind === "peer_message") {
        item.text = sOrNull(m["text"]);
        item.reply = sOrNull(m["reply"]);
      }
    }
  }

  /** The project's own Tamma model, or null when it follows the global order. */
  async projectTammaModel(projectId: string): Promise<SettingsEntry | null> {
    const raw = obj(await this.call({ op: "routing_order_get", role: "orchestrator", project_id: projectId }));
    const chain = obj(raw["chain"]);
    if (obj(chain["scope"])["project"] !== projectId) return null;
    const first = obj(arr(chain["entries"])[0]);
    const id = sOrNull(first["instance_id"]);
    return id ? { instance_id: id, model: s(first["model"]) } : null;
  }

  /** Whether the project's folder has Git now (read from the folder, not remembered). */
  async projectGitStatus(projectId: string): Promise<boolean> {
    const git = b(obj(await this.call({ op: "project_git_status", project_id: projectId }))["git"]);
    const project = this.state.projects.find((p) => p.id === projectId);
    if (project) project.git = git;
    return git;
  }

  /**
   * "Make this a Git repo": `git init` in the project's own folder (`git.init`). The person's
   * own click, so it runs without asking. Returns Git's identity warning, if any.
   */
  async makeProjectGitRepo(projectId: string): Promise<string | null> {
    const raw = obj(await this.call({ op: "project_git_init", project_id: projectId }));
    const project = this.state.projects.find((p) => p.id === projectId);
    if (project) {
      project.git = true;
      const branch = sOrNull(raw["branch"]);
      if (branch) project.branch = branch;
    }
    return sOrNull(raw["git_identity_warning"]);
  }

  /** Whether the project's Tamma may ask Jev while it reasons (`project.jev_reasoning`). */
  async projectJevReasoning(projectId: string): Promise<boolean> {
    return b(obj(await this.call({ op: "project_jev_reasoning_get", project_id: projectId }))["enabled"]);
  }

  /** Turns it on or off; returns the value now in effect. Consent and a key are still needed. */
  async setProjectJevReasoning(projectId: string, enabled: boolean): Promise<boolean> {
    return b(obj(await this.call({ op: "project_jev_reasoning_set", project_id: projectId, enabled }))["enabled"]);
  }

  /** The pre-commit secret check: the global switch and each project's state (codes only). */
  async secretHookStatus(): Promise<SecretHookStatus> {
    return parseSecretHookStatus(await this.call({ op: "secret_hook_status" }));
  }

  /** "Block secret files in my own commits" for every project; returns what is now in effect. */
  async setSecretHook(enabled: boolean): Promise<SecretHookStatus> {
    return parseSecretHookStatus(await this.call({ op: "secret_hook_set", enabled }));
  }

  /** One project's own switch (null follows the global one again). */
  async setProjectSecretHook(projectId: string, enabled: boolean | null): Promise<SecretHookStatus> {
    return parseSecretHookStatus(await this.call({ op: "project_secret_hook_set", project_id: projectId, enabled }));
  }

  /**
   * Choose the project's own Tamma model (null = follow the global order). The chosen
   * model goes first; the global order follows it so running out still falls back.
   */
  async setProjectTammaModel(projectId: string, choice: SettingsEntry | null): Promise<void> {
    if (!choice) {
      await this.call({ op: "project_tamma_model_clear", project_id: projectId });
    } else {
      const global = obj(obj(await this.call({ op: "routing_order_get", role: "orchestrator" }))["chain"]);
      const rest = arr(global["entries"]).map(obj)
        .map((e) => ({ instance_id: s(e["instance_id"]), model: s(e["model"]) }))
        .filter((e) => e.instance_id && !(e.instance_id === choice.instance_id && e.model === choice.model));
      await this.call({ op: "project_tamma_model_set", project_id: projectId, entries: [choice, ...rest].slice(0, 64) });
    }
    if (projectId === this.chatProjectId) void this.loadChatProvider();
  }

  markAgentMessagesRead(threadId: string): void {
    if (threadId in this.state.unreadAgentMessages) {
      delete this.state.unreadAgentMessages[threadId];
    }
  }

  hasUnreadAgentMessages(threadId: string): boolean {
    return (this.state.unreadAgentMessages[threadId]?.length ?? 0) > 0;
  }

  threadTitle(threadId: string | null | undefined, explicit?: string | null): string {
    if (explicit && explicit.trim().length > 0) return explicit.trim();
    if (!threadId) return "another thread";
    const remembered = this.state.threadTitles[threadId];
    if (remembered) return remembered;
    const proj = this.state.projects.find((p) => p.id === threadId);
    if (proj) return proj.name;
    const sub = this.state.subThreads.find((s) => s.id === threadId);
    if (sub) return sub.title || `@${sub.agent}`;
    return threadId;
  }

  async loadAgentMessagingSettings(): Promise<AgentMessagingSettings> {
    const raw = await this.request("daemon_call", { op: { op: "config_resolve" } });
    const value = obj(obj(raw)["value"]);
    const messaging = obj(obj(value["agents"])["messaging"]);
    const next: AgentMessagingSettings = {
      enabled: typeof messaging["enabled"] === "boolean" ? messaging["enabled"] : DEFAULT_AGENT_MESSAGING_SETTINGS.enabled,
      crossProject:
        typeof messaging["cross_project"] === "boolean"
          ? messaging["cross_project"]
          : DEFAULT_AGENT_MESSAGING_SETTINGS.crossProject,
    };
    this.state.agentMessaging = next;
    return next;
  }

  async setAgentMessaging(key: "enabled" | "cross_project", value: boolean): Promise<unknown> {
    const result = await this.request("daemon_call", {
      op: { op: "config_set_local", path: `agents.messaging.${key}`, value },
    });
    this.state.agentMessaging = {
      ...this.state.agentMessaging,
      ...(key === "enabled" ? { enabled: value } : { crossProject: value }),
    };
    return result;
  }

  // -- Epic D12 fast structured decisions (TypeSafe Jev) ----------------------

  private enqueueFastDecisionWrite<T>(task: () => Promise<T>): Promise<T> {
    const run = this.fastDecisionWriteQueue.then(task, task);
    this.fastDecisionWriteQueue = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  async loadFastDecisionSettings(): Promise<FastDecisionSettings> {
    const raw = await this.request("daemon_call", { op: { op: "config_resolve" } });
    const next = extractFastDecisionSettings(raw);
    this.state.fastDecisions = next;
    return next;
  }

  private parseFastDecisionKeyStatus(raw: unknown): DecisionKeyStatus {
    const data = obj(raw);
    const present = b(data["present"]);
    const rawLast4 = sOrNull(data["last4"]);
    const last4 = present && rawLast4 && rawLast4.length <= 4 ? rawLast4 : null;
    this.state.fastDecisionKeyPresent = present;
    this.state.fastDecisionKeyLast4 = last4;
    return { present, last4 };
  }

  /** Loads the open secret cards. Only Tamma Desktop may see them. */
  async refreshSecretRequests(): Promise<SecretRequestItem[]> {
    const raw = await this.request("daemon_call", { op: { op: "secret_request_list" } });
    this.secretRequests = parseSecretRequests(raw);
    return this.secretRequests;
  }

  /**
   * Answers a secret card: a typed value, a 1Password reference, an approval or "not now".
   * The value is passed through once and never stored here or read back.
   */
  async answerSecretRequest(
    id: string,
    answer:
      | { value: string; addToGitignore?: boolean }
      | { provider: string; reference: string; addToGitignore?: boolean }
      | { approve: true; addToGitignore?: boolean }
      | { decline: true },
  ): Promise<{ status: string; message: string | null }> {
    const op: Record<string, unknown> = { op: "secret_request_answer", request_id: id };
    if ("decline" in answer) op["decline"] = true;
    else {
      if ("value" in answer) op["value"] = answer.value;
      if ("provider" in answer) {
        op["provider"] = answer.provider;
        op["reference"] = answer.reference;
      }
      if ("approve" in answer) op["approve"] = true;
      if (answer.addToGitignore) op["add_to_gitignore"] = true;
    }
    // Taken before the call: the failure event can refresh the list (dropping this card)
    // before the answer itself comes back.
    const card = this.secretRequests.find((r) => r.id === id);
    const raw = obj(await this.request("daemon_call", { op: op as never }));
    const status = s(raw["status"]) || "saved";
    const message = sOrNull(raw["message"]);
    this.secretRequests = this.secretRequests.filter((r) => r.id !== id);
    if (status === "failed" && card) {
      // The daemon closed the card; keep it here so the person can read why.
      const failure = message ?? "The secret could not be saved.";
      this.failedSecretRequests = [...this.failedSecretRequests.filter((r) => r.id !== id), { ...card, failure }];
    }
    void this.refreshSecretRequests().catch(() => {});
    return { status, message };
  }

  /** Dismisses a card whose save failed. */
  dismissSecretRequest(id: string): void {
    this.failedSecretRequests = this.failedSecretRequests.filter((r) => r.id !== id);
  }

  /** Whether this computer's secure key store is ready (null when unknown). */
  async keyStoreReady(): Promise<boolean | null> {
    const raw = await this.request("daemon_call", { op: { op: "secret_providers_list" } });
    return keyStoreReady(raw);
  }

  /** Settings: an account's credential variables ("set" and last 4 only). */
  async accountSecrets(instanceId: string): Promise<SecretEnvVar[]> {
    const raw = await this.request("daemon_call", { op: { op: "provider_secret_env_list", instance_id: instanceId } });
    return parseSecretEnv(raw);
  }

  async setAccountSecret(
    instanceId: string,
    name: string,
    input: { value: string } | { provider: string; reference: string },
  ): Promise<SecretEnvVar[]> {
    const raw = await this.request("daemon_call", {
      op: { op: "provider_secret_env_set", instance_id: instanceId, name, ...input },
    });
    return parseSecretEnv(raw);
  }

  async removeAccountSecret(instanceId: string, name: string): Promise<SecretEnvVar[]> {
    const raw = await this.request("daemon_call", { op: { op: "provider_secret_env_remove", instance_id: instanceId, name } });
    return parseSecretEnv(raw);
  }

  async setFastDecisionKeyReference(provider: string, reference: string): Promise<DecisionKeyStatus> {
    const raw = await this.request("daemon_call", { op: { op: "decision_key_reference", provider, reference } });
    return this.parseFastDecisionKeyStatus(raw);
  }

  async checkFastDecisionKey(): Promise<DecisionKeyStatus> {
    const raw = await this.request("daemon_call", { op: { op: "decision_key_check" } });
    return this.parseFastDecisionKeyStatus(raw);
  }

  async setFastDecisionKey(key: string): Promise<DecisionKeyStatus> {
    const raw = await this.request("daemon_call", { op: { op: "decision_key_set", key } });
    return this.parseFastDecisionKeyStatus(raw);
  }

  async clearFastDecisionKey(): Promise<DecisionKeyStatus> {
    const raw = await this.request("daemon_call", { op: { op: "decision_key_clear" } });
    return this.parseFastDecisionKeyStatus(raw);
  }

  async verifyFastDecisionKey(): Promise<DecisionKeyVerifyResult> {
    const raw = await this.request("daemon_call", { op: { op: "decision_key_verify" } });
    const data = obj(raw);
    const valid = b(data["valid"]);
    const rawStatus = s(data["status"]);
    const status: DecisionKeyVerifyStatus =
      rawStatus === "valid" ||
      rawStatus === "rejected" ||
      rawStatus === "rate_limited" ||
      rawStatus === "unreachable" ||
      rawStatus === "missing"
        ? rawStatus
        : valid
          ? "valid"
          : "unreachable";
    if (status === "missing") {
      this.state.fastDecisionKeyPresent = false;
      this.state.fastDecisionKeyLast4 = null;
    }
    return { valid, status };
  }

  async setFastDecisionConsent(consent: boolean): Promise<FastDecisionSettings> {
    return this.enqueueFastDecisionWrite(async () => {
      const result = await this.request("daemon_call", {
        op: { op: "config_set_local", path: "decisions.consent", value: consent },
      });
      const gen = obj(result)["generation"];
      const next: FastDecisionSettings = {
        ...this.state.fastDecisions,
        consent,
        // The daemon records the current consent text version with the consent.
        consentOutdated: false,
        generation: typeof gen === "number" && Number.isFinite(gen) ? gen : this.state.fastDecisions.generation,
      };
      this.state.fastDecisions = next;
      return next;
    });
  }

  /** `abstract` is the opt-in privacy mode; `full` (the default) sends real code and text. */
  async setFastDecisionContextMode(contextMode: DecisionContextMode): Promise<FastDecisionSettings> {
    return this.enqueueFastDecisionWrite(async () => {
      const result = await this.request("daemon_call", {
        op: { op: "config_set_local", path: "decisions.context_mode", value: contextMode },
      });
      const gen = obj(result)["generation"];
      const next: FastDecisionSettings = {
        ...this.state.fastDecisions,
        contextMode,
        generation: typeof gen === "number" && Number.isFinite(gen) ? gen : this.state.fastDecisions.generation,
      };
      this.state.fastDecisions = next;
      return next;
    });
  }

  async setFastDecisionActEnabled(actEnabled: boolean): Promise<FastDecisionSettings> {
    return this.enqueueFastDecisionWrite(async () => {
      if (actEnabled && (!this.state.fastDecisions.consent || this.state.fastDecisionKeyPresent !== true)) {
        throw new Error("Accept consent and save a TypeSafe key first.");
      }
      const result = await this.request("daemon_call", {
        op: { op: "config_set_local", path: "decisions.act_enabled", value: actEnabled },
      });
      const gen = obj(result)["generation"];
      const next: FastDecisionSettings = {
        ...this.state.fastDecisions,
        actEnabled,
        generation: typeof gen === "number" && Number.isFinite(gen) ? gen : this.state.fastDecisions.generation,
      };
      this.state.fastDecisions = next;
      return next;
    });
  }

  async setFastDecisionPoint(
    pointId: DecisionPointId,
    policy: DecisionPointPolicy,
  ): Promise<FastDecisionSettings> {
    return this.enqueueFastDecisionWrite(async () => {
      if (policy.mode !== "off" && !this.state.fastDecisions.consent) {
        throw new Error("Accept consent before enabling a decision point.");
      }
      const wire = toPointPolicyWire(pointId, policy);
      const result = await this.request("daemon_call", {
        op: { op: "config_set_local", path: `decisions.${pointId}`, value: wire },
      });
      const gen = obj(result)["generation"];
      const next: FastDecisionSettings = {
        ...this.state.fastDecisions,
        points: {
          ...this.state.fastDecisions.points,
          [pointId]: {
            mode: policy.mode,
            thresholds: { ...policy.thresholds },
            deadline_ms: wire.deadline_ms,
            retry_budget: wire.retry_budget,
            role_models: pointId === "P3" ? { ...policy.role_models } : {},
          },
        },
        generation: typeof gen === "number" && Number.isFinite(gen) ? gen : this.state.fastDecisions.generation,
      };
      this.state.fastDecisions = next;
      return next;
    });
  }

  // -- Epic D7 mobile companion pairing & device management -------------------

  async loadRemoteSettings(): Promise<RemoteTransportSettings> {
    let raw: unknown;
    try {
      raw = await this.request("daemon_call", { op: { op: "remote_config_get" } });
    } catch {
      raw = await this.request("daemon_call", { op: { op: "config_resolve" } });
    }
    const next = extractRemoteTransportSettings(raw);
    this.state.remoteSettings = next;
    return next;
  }

  async setRemoteSetting(
    path: "remote.lan.enabled" | "remote.relay.enabled" | "remote.relay.url",
    value: boolean | string,
  ): Promise<unknown> {
    const current = this.state.remoteSettings;
    const next: RemoteTransportSettings = {
      ...current,
      ...(path === "remote.lan.enabled" && typeof value === "boolean" ? { lanEnabled: value } : {}),
      ...(path === "remote.relay.enabled" && typeof value === "boolean" ? { relayEnabled: value } : {}),
      ...(path === "remote.relay.url" && typeof value === "string" ? { relayUrl: value } : {}),
    };
    let result: unknown;
    try {
      const trimmedUrl = next.relayUrl.trim();
      result = await this.request("daemon_call", {
        op: {
          op: "remote_config_set",
          lan_enabled: next.lanEnabled,
          ...(next.lanBind ? { lan_bind: next.lanBind } : {}),
          ...(next.lanPort !== undefined ? { lan_port: next.lanPort } : {}),
          relay_enabled: next.relayEnabled,
          ...(trimmedUrl ? { relay_url: trimmedUrl } : {}),
        },
      });
      const updated = extractRemoteTransportSettings(result);
      this.state.remoteSettings = {
        ...next,
        ...updated,
        relayUrl: path === "remote.relay.url" && trimmedUrl === "" ? "" : updated.relayUrl,
      };
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      if (!/unknown method|not found|unsupported/i.test(msg)) throw e;
      result = await this.request("daemon_call", {
        op: { op: "config_set_local", path, value },
      });
      this.state.remoteSettings = next;
    }
    void this.loadRemoteStatus().catch(() => {});
    return result;
  }

  async loadDevices(): Promise<PairedDevice[]> {
    const raw = await this.request("daemon_call", { op: { op: "device_list" } });
    const list = normalizeDeviceList(raw);
    this.state.pairedDevices = list;
    return list;
  }

  async loadPendingPairings(): Promise<PendingPairingRequest[]> {
    const raw = await this.request("daemon_call", { op: { op: "device_pair_pending" } });
    const list = normalizePendingList(raw);
    this.state.pendingPairings = list;
    return list;
  }

  async loadRemoteStatus(): Promise<RemoteStatus | null> {
    const raw = await this.request("daemon_call", { op: { op: "remote_status" } });
    const status = normalizeRemoteStatus(raw);
    this.state.remoteStatus = status;
    return status;
  }

  async startDevicePairing(ttlMs?: number): Promise<PairingInvitation> {
    const raw = await this.request("daemon_call", {
      op: ttlMs === undefined ? { op: "device_pair_start" } : { op: "device_pair_start", ttl_ms: ttlMs },
    });
    const inv = normalizePairingInvitation(raw);
    if (!inv) throw new Error("Daemon returned an invalid pairing invitation.");
    return inv;
  }

  async approveDevicePairing(requestId: string, sas?: string): Promise<unknown> {
    const result = await this.request("daemon_call", {
      op: sas ? { op: "device_pair_approve", request_id: requestId, sas } : { op: "device_pair_approve", request_id: requestId },
    });
    this.state.pendingPairings = this.state.pendingPairings.filter((p) => p.requestId !== requestId);
    await Promise.all([
      this.loadDevices().catch(() => {}),
      this.loadPendingPairings().catch(() => {}),
    ]);
    return result;
  }

  async rejectDevicePairing(requestId: string): Promise<unknown> {
    const result = await this.request("daemon_call", {
      op: { op: "device_pair_reject", request_id: requestId },
    });
    this.state.pendingPairings = this.state.pendingPairings.filter((p) => p.requestId !== requestId);
    return result;
  }

  async revokeDevice(deviceId: string): Promise<unknown> {
    const result = await this.request("daemon_call", {
      op: { op: "device_revoke", device_id: deviceId },
    });
    const existing = this.state.pairedDevices.find((d) => d.deviceId === deviceId);
    if (existing) {
      existing.status = "revoked";
      existing.revokedAt = Date.now();
      existing.activeSessions = 0;
      existing.pushEnabled = false;
    }
    await this.loadDevices().catch(() => {});
    return result;
  }

  async connectComputerPeer(uri: string, route?: string): Promise<PeerConnectChallenge> {
    const raw = await this.request("daemon_call", {
      op: route ? { op: "device_peer_connect", uri, route } : { op: "device_peer_connect", uri },
    });
    const challenge = normalizePeerConnectChallenge(raw);
    if (!challenge) throw new Error("Could not start pairing with the other computer.");
    return challenge;
  }

  async completeComputerPeer(pairingId: string, sas: string, label?: string): Promise<unknown> {
    const trimmed = label?.trim();
    const result = await this.request("daemon_call", {
      op: trimmed
        ? { op: "device_peer_complete", pairing_id: pairingId, sas, label: trimmed }
        : { op: "device_peer_complete", pairing_id: pairingId, sas },
    });
    await this.loadDevices().catch(() => {});
    return result;
  }

  /** Sends one chat message straight to the project's Tamma, on the project's own model. */
  async sendOrc(text: string, commandId?: string, targetAskId?: string | null): Promise<string | null> {
    const project_id = this.chatProjectId;
    if (!project_id) throw new Error(i18n.t("chat.select"));
    const now = Date.now();
    const replyToAskId = commandId
      ? attachOpenAskAnswer(this.state, project_id, commandId, text, now, targetAskId)
      : null;
    if (commandId) {
      pushThread(this.state, project_id, {
        kind: "message",
        id: commandId,
        at: now,
        role: "user",
        author: "you",
        streaming: false,
        text,
        ...(replyToAskId ? { replyToAskId } : {}),
      });
    }
    const echo = commandId ? this.state.threads[project_id]?.find(item => item.id === commandId) : undefined;
    this.chatInFlight[project_id] = (this.chatInFlight[project_id] ?? 0) + 1;
    this.wakeWatch?.();
    let result;
    try {
      result = obj(await this.request("daemon_call", {
        op: {
          op: "orc_chat",
          project_id,
          text,
          ...(commandId ? { command_id: commandId } : {}),
        },
      }));
    } catch (error) {
      if (echo) this.state.threads[project_id] = this.state.threads[project_id]?.filter(item => item !== echo) ?? [];
      if (replyToAskId) detachOpenAskAnswer(this.state, project_id, replyToAskId);
      throw error;
    } finally {
      const remaining = (this.chatInFlight[project_id] ?? 1) - 1;
      if (remaining > 0) this.chatInFlight[project_id] = remaining;
      else delete this.chatInFlight[project_id];
      if (!this.chatInFlight[project_id] && !this.chatSessions[project_id]) {
        delete this.chatStreams[project_id];
      }
    }
    return typeof result["reply"] === "string" ? result["reply"] : null;
  }

  /** Each project's chat queue as the daemon has it: waiting, being read, or not read. */
  chatQueues = $state<Record<string, QueuedMessage[]>>({});

  /** Projects whose queue is paused. */
  chatPauses = $state<Record<string, QueuePause>>({});

  /** What there was to see in each project's chat when its queue was last read, for an edit that begins. */
  queueSeen: Record<string, string> = {};

  /** Reads `projectId`'s queue again (after a send, or an `ORC.QUEUE.CHANGED` event). */
  async loadQueue(projectId: string): Promise<void> {
    const raw = obj(await this.call({ op: "orc_queue_list", project_id: projectId }));
    this.chatQueues[projectId] = parseQueue(raw);
    const failure = sOrNull(raw["paused"]);
    if (failure) this.chatPauses[projectId] = { failure, resumesItself: raw["resumes_itself"] === true };
    else delete this.chatPauses[projectId];
    const seen = sOrNull(raw["seen"]);
    if (seen) this.queueSeen[projectId] = seen;
    else delete this.queueSeen[projectId];
  }

  /**
   * Stores one chat message in a project's queue (the open one, unless given) at once; Tamma
   * reads it after those sent before it. `pick` is the account, model and options chosen in
   * the message box.
   */
  async enqueueChat(
    text: string,
    commandId: string,
    pick?: ChatModelPick | null,
    attachments?: readonly DraftAttachment[] | null,
    project_id: string | null = this.chatProjectId,
  ): Promise<void> {
    if (!project_id) throw new Error(i18n.t("chat.select"));
    const staged = attachments && attachments.length > 0 ? attachments : null;
    const options = pickOptions(pick);
    if (staged) {
      this.state.sentFiles[commandId] = staged.map(({ id, name, sizeBytes, lineCount, preview, content }) => ({
        id, name, sizeBytes, lineCount, preview, content,
      }));
    }
    await this.call({
      op: "orc_queue_enqueue",
      project_id,
      text,
      command_id: commandId,
      ...(staged ? { attachments: staged.map((a) => ({ name: a.name, content: a.content, mime_type: a.mimeType })) } : {}),
      ...(pick ? { model: { instance_id: pick.instance_id, model: pick.model }, ...(options ? { options } : {}) } : {}),
    });
    this.wakeWatch?.();
    await this.loadQueue(project_id).catch(() => {});
  }

  /**
   * Changes a message still waiting; refused once Tamma has picked it up. `seen` is
   * {@link queueSeen} when the person began to change it.
   */
  async editQueued(projectId: string, queueId: string, text: string, seen?: string): Promise<void> {
    await this.call({ op: "orc_queue_edit", project_id: projectId, queue_id: queueId, text, ...(seen ? { seen } : {}) });
    await this.loadQueue(projectId).catch(() => {});
  }

  /** Takes back a message still waiting, or dismisses one Tamma could not read. */
  async removeQueued(projectId: string, queueId: string): Promise<void> {
    await this.call({ op: "orc_queue_remove", project_id: projectId, queue_id: queueId });
    const sent = this.chatQueues[projectId]?.find((m) => m.queueId === queueId)?.commandId;
    if (sent) delete this.state.sentFiles[sent];
    await this.loadQueue(projectId).catch(() => {});
  }

  /** A message Tamma could not read waits again, as the person chose. */
  async sendQueuedAgain(projectId: string, queueId: string): Promise<void> {
    await this.call({ op: "orc_queue_send_again", project_id: projectId, queue_id: queueId });
    this.wakeWatch?.();
    await this.loadQueue(projectId).catch(() => {});
  }

  /** The person has a paused queue read on now. */
  async resumeQueue(projectId: string): Promise<void> {
    await this.call({ op: "orc_queue_resume", project_id: projectId });
    this.wakeWatch?.();
    await this.loadQueue(projectId).catch(() => {});
  }

  /** A reply is on its way in `projectId`: a direct send, or a queued message being read. */
  private chatBusy(projectId: string): boolean {
    return Boolean(this.chatInFlight[projectId]) || (this.chatQueues[projectId]?.some((m) => m.state === "picked") ?? false);
  }

  private async liveTurns() {
    const raw = obj(await this.request("daemon_call", { op: { op: "provider_turn_list" } }));
    return Array.isArray(raw["turns"]) ? raw["turns"].map(obj).filter(t => t["status"] === "running" && typeof t["turn_id"] === "string") : [];
  }

  async steerSubThread(sub: SubThread, text: string) {
    let source: string | undefined;
    let delivery: "chat.delivered" | "chat.pending" | "chat.queued" = "chat.queued";
    if (sub.workflowStage) {
      const active = (await this.liveTurns()).find(t => t["sub_thread_id"] === sub.id && t["project_id"] === sub.projectId);
      if (!active) throw new Error(i18n.t("chat.inactive"));
      const result = obj(await this.request("daemon_call", { op: { op: "provider_turn_steer", turn_id: String(active["turn_id"]), input: text } }));
      if (typeof result["message_id"] === "string") source = result["message_id"];
      delivery = result["delivered"] === true ? "chat.delivered" : "chat.pending";
    } else {
      const response = obj(await this.request("daemon_call", { op: { op: "thread_send", thread_id: sub.id, text } }));
      if (typeof response["message_id"] !== "string") throw new Error(i18n.t("chat.uncertain"));
      source = response["message_id"];
      if (response["delivered"] === true) delivery = "chat.delivered";
      else if (response["delivery"] === "mid_turn") delivery = "chat.pending";
    }
    if (source) this.lastSteerIds[sub.id] = source;
    else delete this.lastSteerIds[sub.id];
    try {
      await this.request("daemon_call", { op: { op: "orc_steer_mirror", project_id: sub.projectId, sub_thread_id: sub.id, text, ...(source ? { source_message_id: source } : {}) } });
      return i18n.t(delivery);
    } catch {
      return i18n.t(delivery) + " " + i18n.t("chat.unmirrored");
    }
  }

  /** H6: sites that asked for caller info in a live chat turn; a card shows each one until dismissed. */
  callerInfo = $state<CallerInfoNotice[]>([]);

  private noteCallerInfo(projectId: string, turn: string, events: readonly TurnStreamEvent[]): void {
    for (const e of events) {
      if (!e.netCallerInfo) continue;
      const id = `${turn}/${e.seq}`;
      if (this.callerInfo.some((n) => n.id === id)) continue;
      this.callerInfo = [...this.callerInfo.slice(-19), { id, projectId, ...e.netCallerInfo, at: Date.now() }];
    }
  }

  dismissCallerInfo(id: string): void {
    this.callerInfo = this.callerInfo.filter((n) => n.id !== id);
  }
  chatSessions = $state<Record<string, string>>({});
  approvalTime = $state(Date.now());

  chatStreams = $state<Record<string, ChatStream>>({});
  private chatTurnCursors = new Map<string, number>();
  private chatInFlight = $state<Record<string, number>>({});
  private wakeWatch: (() => void) | null = null;

  watchApprovals() {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let running = false;
    const graceMs = 300;
    let firstSeen = new Map<string, number>();
    let nextApprovalCheck = Infinity;
    const drainedTurns = new Set<string>();
    const schedule = () => {
      if (stopped) return;
      clearTimeout(timer);
      const activeChat = Object.keys(this.chatSessions).length > 0 || Object.keys(this.chatInFlight).length > 0
        || Object.keys(this.chatQueues).some((project) => this.chatBusy(project));
      timer = setTimeout(() => void refresh(), Math.min(activeChat ? 40 : 500, nextApprovalCheck));
    };
    const refresh = async () => {
      if (stopped || running) return;
      running = true;
      nextApprovalCheck = Infinity;
      try {
        const live = await this.liveTurns();
        if (stopped) return;
        this.liveChildren = live.map(t => t["sub_thread_id"]).filter((id): id is string => typeof id === "string");
        const liveChatByProject = new Map<string, string[]>();
        for (const t of live) {
          if (
            typeof t["project_id"] === "string" &&
            (t["workflow_id"] === `orc-${t["project_id"]}` ||
              (typeof t["workflow_id"] === "string" &&
                t["workflow_id"].startsWith(`orc-${t["project_id"]}:`))) &&
            !t["sub_thread_id"]
          ) {
            const proj = String(t["project_id"]);
            const list = liveChatByProject.get(proj) ?? [];
            list.push(String(t["turn_id"]));
            liveChatByProject.set(proj, list);
          }
        }
        const nextChatSessions: Record<string, string> = {};
        for (const [proj, turnIds] of liveChatByProject.entries()) {
          const current = this.chatStreams[proj]?.turn ?? this.chatSessions[proj];
          nextChatSessions[proj] = current && turnIds.includes(current) ? current : turnIds[0]!;
        }
        this.chatSessions = nextChatSessions;
        // Keep accumulated segments while a chat reply is still in flight across tool steps;
        // drain any final buffered events of a just-finished turn once before a successor starts.
        const drainTurns: { project: string; turn: string; after: number }[] = [];
        for (const project of Object.keys(this.chatStreams)) {
          const prev = this.chatStreams[project];
          if (!prev) continue;
          const activeTurn = this.chatSessions[project];
          if (activeTurn !== prev.turn) {
            if (this.chatBusy(project)) {
              if (!drainedTurns.has(prev.turn)) {
                drainedTurns.add(prev.turn);
                drainTurns.push({ project, turn: prev.turn, after: prev.after });
              }
            } else if (!activeTurn) {
              delete this.chatStreams[project];
            }
          }
        }
        if (drainTurns.length) {
          await Promise.all(drainTurns.map(async ({ project, turn, after }) => {
            try {
              const page = normalizeTurnPage(await this.request("daemon_call", { op: { op: "provider_turn_events", turn_id: turn, limit: 256, after_seq: after } }));
              if (!stopped && this.chatStreams[project]?.turn === turn && page.events.length) {
                this.noteCallerInfo(project, turn, page.events);
                approvalRecords.noteTurnEvents(page.events);
                this.chatStreams[project] = appendChatTurnEvents(this.chatStreams[project], turn, page.nextAfterSeq, page.events);
              }
            } catch {
              // Finished turn may already have been pruned; keep accumulated text.
            }
          }));
        }
        const turns = live.filter(t => this.chatSessions[String(t["project_id"])] === t["turn_id"] || Number(t["pending_approvals"]) > 0);
        const pages = await Promise.all(turns.map(async t => {
          const project = String(t["project_id"]);
          const turn = String(t["turn_id"]);
          const chat = this.chatSessions[project] === turn;
          const prev = this.chatStreams[project];
          const after_seq =
            (prev && prev.turn === turn ? prev.after : undefined) ??
            this.chatTurnCursors.get(turn);
          const page = normalizeTurnPage(await this.request("daemon_call", { op: { op: "provider_turn_events", turn_id: turn, limit: chat ? 256 : 1, ...(after_seq !== undefined ? { after_seq } : {}) } }));
          if (chat && !stopped) {
            this.chatTurnCursors.set(turn, page.nextAfterSeq);
            this.noteCallerInfo(project, turn, page.events);
            approvalRecords.noteTurnEvents(page.events);
            this.chatStreams[project] = appendChatTurnEvents(this.chatStreams[project], turn, page.nextAfterSeq, page.events);
          }
          return page.approvals.map(a => ({ ...a, projectId: String(t["project_id"] ?? ""), subThreadId: typeof t["sub_thread_id"] === "string" ? t["sub_thread_id"] : null }));
        }));
        if (!stopped) {
          const now = Date.now();
          const current = new Map<string, number>();
          this.approvals = pages.flat().flatMap(approval => {
            const key = JSON.stringify([approval.turnId, approval.requestId]);
            const since = firstSeen.get(key) ?? now;
            current.set(key, since);
            const remaining = since + graceMs - now;
            if (remaining <= 0) return [{ ...approval, seenAt: since }];
            nextApprovalCheck = Math.min(nextApprovalCheck, remaining);
            return [];
          });
          firstSeen = current;
        }
      } catch {
        // The live snapshot is rebuilt on the next successful poll.
      } finally {
        running = false;
        if (!stopped) {
          this.approvalTime = Date.now();
          schedule();
        }
      }
    };
    this.wakeWatch = () => {
      if (stopped) return;
      clearTimeout(timer);
      void refresh();
    };
    void refresh();
    return () => {
      stopped = true;
      clearTimeout(timer);
      this.wakeWatch = null;
      this.approvals = [];
      this.chatSessions = {};
      this.chatStreams = {};
      this.chatInFlight = {};
    };
  }

  call(op: DaemonOp) {
    return this.request("daemon_call", {op});
  }

  async readAutonomy(): Promise<number> {
    const raw = obj(await this.call({op: "governance_dial_get"}));
    const value = raw["value"];
    if (typeof value !== "number" || !Number.isInteger(value) || value < AUTONOMY_MIN || value > AUTONOMY_MAX) throw new Error("Invalid autonomy value from daemon.");
    const summaryRaw = arr(raw["dial_summary"]);
    if (summaryRaw.length > 0) {
      const parsed: ActionClassThreshold[] = [];
      for (const item of summaryRaw) {
        const entry = obj(item);
        const actionClass = s(entry["actionClass"]);
        const label = s(entry["label"]);
        const at = nOrNull(entry["at"]);
        if (actionClass && label && (at === null || (Number.isInteger(at) && at >= AUTONOMY_MIN && at <= AUTONOMY_MAX))) {
          parsed.push({ actionClass, label, at });
        }
      }
      if (parsed.length > 0) this.state.actionCatalog = parsed;
    }
    this.policyReadError = null;
    this.state.autonomy = value;
    // Every action's built-in level, for Settings → Automation → Autonomy (the dial keeps the
    // short `dial_summary` list above).
    const builtIn = builtInLevels(raw["built_in_levels"]);
    if (builtIn.length > 0) this.builtInLevels = builtIn;
    if ("action_overrides" in raw) {
      this.actionOverrides = parseActionOverrides(raw["action_overrides"]);
    }
    const removedAt = raw["custom_levels_removed_at"];
    this.customLevelsRemovedAt = typeof removedAt === "string" && removedAt ? removedAt : null;
    return value;
  }

  async setAutonomy(value: number, surface: PolicySurface = "desktop"): Promise<number> {
    await this.call({op: "governance_dial_set", value, surface});
    return this.readAutonomy();
  }

  async setActionOverride(actionId: string, level: number | null, acknowledged?: string): Promise<void> {
    await this.call({
      op: "governance_action_override_set",
      action_id: actionId,
      level,
      ...(acknowledged ? { acknowledged } : {}),
    });
    await this.readAutonomy();
  }

  setProjectCompleted(projectId: string, completed: boolean): Promise<Receipt> {
    return this.request("set_project_completed", { projectId, completed });
  }

  private upsertConfirmedDecision(next: LawhDecision): void {
    const idx = this.state.decisions.findIndex((d) => d.id === next.id);
    if (idx >= 0) this.state.decisions[idx] = next;
    else this.state.decisions.push(next);
    syncProjectDecisions(this.state, next.projectId);
  }

  /** Loads confirmed Lawh decisions from `tammad` (`lawh.decisions`). */
  async refreshDecisions(opts: { workspace?: string; project?: string; page?: string; status?: "open" | "answered" | "stale" | "withdrawn" } = {}): Promise<LawhDecision[]> {
    // Signed out there is no Lawh: workflow decisions still arrive as tasks and are answered inline.
    if (!lawhAccess.on) return [];
    const raw = await this.request("daemon_call", {
      op: {
        op: "lawh_decisions",
        ...(opts.workspace ? { workspace: opts.workspace } : {}),
        ...(opts.project ? { project: opts.project } : {}),
        ...(opts.page ? { page: opts.page } : {}),
        ...(opts.status ? { status: opts.status } : {}),
      },
    });
    const list = normalizeLawhDecisionList(raw, this.state.decisions);
    for (const d of list) this.upsertConfirmedDecision(d);
    return list;
  }

  private isTaskDecision(decisionId: string, current?: LawhDecision): boolean {
    return current?.source === "task" || decisionId.startsWith("task-");
  }

  /**
   * Resolves the account and model that will handle the project's next chat turn, the way the
   * daemon's own routing would: a dry-run of the order (`routing_simulate`) skips accounts that
   * are signed out, out of quota or cooling down; until an older daemon lacks it, the first
   * entry with such an account stands in.
   */
  async loadChatProvider(): Promise<string | null> {
    const project_id = this.chatProjectId;
    const seq = ++this.chatProviderSeq;
    const [accountsRaw, orderRaw, simulated] = await Promise.all([
      this.call({ op: "provider_account_list" }).catch(() => null),
      this.call({ op: "routing_order_get", role: "orchestrator", ...(project_id ? { project_id } : {}) }).catch(() => null),
      this.call({ op: "routing_simulate", role: "orchestrator", ...(project_id ? { project_id } : {}) }).catch(() => null),
    ]);
    // A newer request (another project, or a fresher read) has started: its reply owns the composer.
    if (seq !== this.chatProviderSeq) return this.chatProvider;
    const accounts = arr(obj(accountsRaw)["accounts"]).map(obj);
    const enabled = accounts.filter((a) => a["enabled"] !== false && typeof a["instance_id"] === "string");
    // The message box picks from the same discovered accounts: one group per account and model.
    this.modelCatalog = catalogFromAccounts(accountsRaw);
    // Same label as the picker's groups; an account without an account label names its model instead.
    const formatAccount = (a: Record<string, unknown>, model?: string | null): string => {
      const base = accountLabel(a);
      return !sOrNull(a["account"]) && model ? `${base} ${model}` : base;
    };
    const show = (account: Record<string, unknown>, model: string | null): string | null => {
      const label = formatAccount(account, model);
      this.chatProvider = label || null;
      this.chatModel = { instance_id: s(account["instance_id"]), model: model ?? "" };
      return this.chatProvider;
    };
    const dryRun = obj(simulated);
    const picked = dryRun["status"] === "selected" ? obj(dryRun["selected"]) : {};
    const simulatedAccount = sOrNull(picked["instance_id"]);
    const routed = enabled.find((a) => a["instance_id"] === simulatedAccount);
    if (routed) return show(routed, sOrNull(picked["model"]));
    const entries = arr(obj(obj(orderRaw)["chain"])["entries"]).map(obj);
    for (const entry of entries) {
      const id = sOrNull(entry["instance_id"]);
      if (!id) continue;
      const acct = enabled.find((a) => a["instance_id"] === id && canRunNow(a));
      if (acct) return show(acct, sOrNull(entry["model"]));
    }
    const first = enabled.find(canRunNow) ?? enabled[0];
    if (!first) {
      this.chatProvider = null;
      this.chatModel = null;
      return null;
    }
    return show(first, sOrNull(first["default_model"]));
  }

  private normalizeTaskItem(raw: unknown, existing?: LawhDecision): LawhDecision | null {
    const o = obj(raw);
    const id = sOrNull(o["task_id"]);
    if (!id) return null;
    const kind = sOrNull(o["kind"]);
    const taskKind =
      kind === "acceptance" || kind === "clarification" || kind === "action" || kind === "escalation" || kind === "governance_change" || kind === "peer_message" || kind === "reviewer" || kind === "help" || kind === "test_command" || kind === "repo_confirm" || kind === "asked_drop"
        ? kind
        : existing?.taskKind;
    const state = s(o["state"], "pending");
    const response = obj(o["response"]);
    const decidedOption = sOrNull(response["decision"]);
    // The person's own words with the answer. A note Tamma wrote for an answer with no text
    // (one given in Lawh) is marked `system_note` and is not theirs to show as a reply.
    const answerNote =
      state !== "pending" && response["system_note"] !== true ? (sOrNull(response["feedback"]) ?? sOrNull(response["reason"])) : null;
    const subject = obj(o["subject"]);
    const subjectKind = sOrNull(subject["kind"]) ?? existing?.subjectKind;
    const notDone = subjectKind === "not_done" || (!subjectKind && existing?.notDone === true);
    const checks = notDone
      ? { notDoneChecks: Array.isArray(subject["failed_checks"]) ? readFailedChecks(subject) : existing?.notDoneChecks ?? [] }
      : {};
    const isUnconfinedCheck = subject["unconfined_check"] === true || existing?.unconfinedCheck === true;
    const display = {
      documentType: existing?.documentType ?? null,
      documentBody: existing?.documentBody ?? null,
      ...(isUnconfinedCheck ? { unconfinedCheck: true } : {}),
      ...checks,
    };
    const notDoneAcceptAsIs =
      (subjectKind === "not_done" && subject["accept_as_is"] === true) || existing?.notDoneAcceptAsIs === true;
    const docId = subject["kind"] === "document" ? sOrNull(subject["id"]) : sOrNull(subject["document_id"]);
    const isEscalated = taskKind === "escalation" || sOrNull(subject["escalated_from"]) !== null || existing?.escalated === true;
    const isComputerOnly = subject["computer_only"] === true || existing?.computerOnly === true;
    const revision = Math.max(1, Math.trunc(n(o["revision"], existing?.taskRevision ?? 1)));
    const questions = taskKind === "clarification" ? clarificationQuestions(subject) : [];
    const helpOptions =
      taskKind === "help" && Array.isArray(subject["options"])
        ? [
            ...(subject["options"] as unknown[]).flatMap((raw) => {
              const opt = obj(raw);
              const optId = sOrNull(opt["id"]);
              return optId ? [{ id: optId, label: s(opt["label"], optId), votes: 0, recommended: opt["recommended"] === true }] : [];
            }),
            { id: "request_revision", label: "Reply in your own words", votes: 0, recommended: false },
            { id: "reject", label: "Tell it to stop", votes: 0, recommended: false },
          ]
        : null;
    const isPeerMessage = taskKind === "peer_message" || subject["kind"] === "peer_message";
    // A step that ran out of repairs can be approved only with the well-formed draft it kept
    // (`can_accept`); without one, "Approve and continue" would only run the step again.
    const canAcceptEvidence = obj(subject["evidence"])["can_accept"];
    const validationExhausted =
      taskKind === "escalation" && (o["reason"] === "ValidationExhausted" || typeof canAcceptEvidence === "boolean");
    const offersApproval = !validationExhausted || canAcceptEvidence === true;
    const options =
      notDone && Array.isArray(o["options"])
        ? decisionOptions(o["options"])
        : existing?.options.length
        ? (isComputerOnly ? existing.options.filter((opt) => opt.id !== "escalate") : existing.options)
        : helpOptions
          ? helpOptions
        : taskKind === "reviewer"
          ? REVIEWER_OPTIONS.map((o) => ({ ...o }))
        : taskKind === "asked_drop"
          ? [
              { id: "accept", label: "Keep it", votes: 0, recommended: true },
              { id: "reject", label: "Drop it", votes: 0, recommended: false },
            ]
        : taskKind === "test_command"
          ? [
              { id: "accept", label: "Confirm", votes: 0, recommended: true },
              { id: "request_revision", label: "Edit", votes: 0, recommended: false },
              { id: "reject", label: "Decline", votes: 0, recommended: false },
            ]
        : taskKind === "governance_change" || isPeerMessage
          ? [
              { id: "accept", label: "Allow", votes: 0, recommended: false },
              { id: "reject", label: "Deny", votes: 0, recommended: false },
            ]
          : [
              ...(offersApproval
                ? [
                    {
                      id: "accept",
                      label: taskKind === "escalation" ? "Approve and continue" : "Accept",
                      votes: 0,
                      recommended: taskKind !== "escalation",
                    },
                  ]
                : []),
              { id: "request_revision", label: "Request revision", votes: 0, recommended: taskKind === "escalation" },
              { id: "reject", label: "Reject", votes: 0, recommended: false },
              ...(isEscalated || isComputerOnly ? [] : [{ id: "escalate", label: "Escalate", votes: 0, recommended: false }]),
            ];
    // The inbox always names a waiting test command card's commands (`[]` when none were found);
    // a task without the field (an answer's reply) keeps the ones already loaded.
    const testCommandCandidates =
      taskKind === "test_command" && "candidates" in subject ? commandCandidates(subject["candidates"]) : undefined;
    const lintCommandCandidates =
      taskKind === "test_command" && "lint_candidates" in subject ? commandCandidates(subject["lint_candidates"]) : undefined;
    const lintOnly = (taskKind === "test_command" && subject["lint_only"] === true) || existing?.lintOnly === true;
    const repoConfirm =
      taskKind === "repo_confirm" && s(subject["repo"])
        ? {
            host: s(subject["host"], "github.com"),
            repo: s(subject["repo"]),
            projectId: s(subject["project_id"], s(o["project_id"])),
          }
        : existing?.repoConfirm;
    const blockedInstallHosts =
      subject["kind"] === "deps_install_blocked" && Array.isArray(subject["local_blocked_hosts"])
        ? (subject["local_blocked_hosts"] as unknown[]).flatMap((item) => {
            if (!item || typeof item !== "object") return [];
            const r = item as Record<string, unknown>;
            if (typeof r["host"] !== "string" || typeof r["port"] !== "number") return [];
            const reasonRaw = typeof r["reason"] === "string" ? r["reason"] : "host_not_allowed";
            const reason: BlockedInstallReason =
              reasonRaw === "port_not_allowed" ||
              reasonRaw === "plain_http_not_allowed" ||
              reasonRaw === "private_address" ||
              reasonRaw === "unallowable_address" ||
              reasonRaw === "tamma_port"
                ? reasonRaw
                : "host_not_allowed";
            return [
              {
                host: r["host"],
                port: Math.trunc(r["port"]),
                reason,
                canAllow: r["can_allow"] === true,
                ...(typeof r["requester"] === "string" && r["requester"].length > 0
                  ? { requester: r["requester"] }
                  : {}),
              },
            ];
          })
        : undefined;
    const blockedInstallDefaultScope =
      subject["kind"] === "deps_install_blocked"
        ? subject["local_default_host_scope"] === "computer"
          ? ("computer" as const)
          : ("project" as const)
        : existing?.blockedInstallDefaultScope;
    const blockedInstallUpstreamProxy =
      subject["kind"] === "deps_install_blocked"
        ? subject["local_upstream_proxy_detected"] === true
        : existing?.blockedInstallUpstreamProxy;
    const createdAt = Date.parse(s(o["created_at"]));
    const rawTitle = sOrNull(o["title"]) ?? existing?.title ?? id;
    const commitPush = subject["kind"] === "git-commit-push";
    const hookFiles =
      commitPush && Array.isArray(subject["hook_files"])
        ? (subject["hook_files"] as unknown[]).filter((f): f is string => typeof f === "string")
        : undefined;
    const hookFound =
      commitPush && subject["hook_commands"] && typeof subject["hook_commands"] === "object"
        ? (subject["hook_commands"] as Record<string, unknown>)
        : undefined;
    const hookCommands = hookFound && Array.isArray(hookFound["commands"])
      ? (hookFound["commands"] as unknown[]).flatMap((c) => {
          if (!c || typeof c !== "object") return [];
          const r = c as Record<string, unknown>;
          return typeof r["command"] === "string" && typeof r["level"] === "number"
            ? [{ hook: typeof r["hook"] === "string" ? r["hook"] : "", command: r["command"], level: r["level"] }]
            : [];
        })
      : undefined;
    const hookOpaque = hookFound && Array.isArray(hookFound["opaque"]) ? hookFound["opaque"].length : undefined;
    const hookLevel = commitPush && typeof subject["hook_level"] === "number" ? subject["hook_level"] : undefined;
    const lawhStatus = state === "cancelled" ? ("withdrawn" as const) : existing?.lawhStatus;
    const localCommand = sOrNull(subject["local_command"]);
    const sharedCommand = sOrNull(subject["command"]);
    const command = localCommand ?? sharedCommand ?? existing?.command;
    const localTruncated =
      typeof subject["local_command_truncated"] === "number" && subject["local_command_truncated"] > 0
        ? subject["local_command_truncated"]
        : undefined;
    const sharedTruncated =
      typeof subject["command_truncated"] === "number" && subject["command_truncated"] > 0
        ? subject["command_truncated"]
        : undefined;
    const commandTruncated = localCommand
      ? localTruncated
      : sharedCommand
        ? sharedTruncated
        : existing?.commandTruncated;
    return {
      id,
      projectId: sOrNull(o["project_id"]) ?? existing?.projectId ?? "default",
      title: plainDecisionTitle(rawTitle, display),
      ...checks,
      // A command card's local text (its paths shown) is only in Desktop's own inbox read; the
      // task's `summary` is the copy that may leave this computer.
      summary: plainDecisionSummary(
        sOrNull(subject["local_summary"]) ?? sOrNull(o["summary"]) ?? existing?.summary ?? "",
        display,
      ),
      ...(command ? { command } : {}),
      ...(commandTruncated ? { commandTruncated } : {}),
      url: existing?.url ?? "",
      status: state === "pending" ? "pending" : "decided",
      at: Number.isNaN(createdAt) ? (existing?.at ?? Date.now()) : createdAt,
      severity: s(o["severity"]) === "always_escalate" ? "always_escalate" : (existing?.severity ?? "normal"),
      options,
      myVote: existing?.myVote ?? null,
      lockedOption: state !== "pending" ? (decidedOption ?? existing?.lockedOption ?? null) : null,
      ...(answerNote ? { answerNote } : {}),
      ...(lawhStatus ? { lawhStatus } : {}),
      source: "task",
      ...(taskKind ? { taskKind } : {}),
      ...(subjectKind ? { subjectKind } : {}),
      ...(notDone ? { notDone } : {}),
      ...(notDoneAcceptAsIs ? { notDoneAcceptAsIs } : {}),
      ...(subject["kind"] === "not_done" ? { notDoneOpen: readNotDoneOpenWork(subject) } : {}),
      taskRevision: revision,
      ...(isEscalated ? { escalated: true } : {}),
      ...(isComputerOnly ? { computerOnly: true } : {}),
      ...(isUnconfinedCheck ? { unconfinedCheck: true } : {}),
      ...(taskKind === "escalation" ? { escalation: readEscalation(rawTitle, subject, o["reason"], existing?.escalation) } : {}),
      ...(sOrNull(o["workflow_id"]) ? { workflowId: s(o["workflow_id"]) } : existing?.workflowId ? { workflowId: existing.workflowId } : {}),
      ...(docId ? { documentId: docId } : existing?.documentId ? { documentId: existing.documentId } : {}),
      ...(existing?.documentType ? { documentType: existing.documentType } : {}),
      ...(existing?.documentBody ? { documentBody: existing.documentBody } : {}),
      ...(existing?.stepTitles ? { stepTitles: existing.stepTitles } : {}),
      ...(questions.length ? { questions } : existing?.questions ? { questions: existing.questions } : {}),
      ...(testCommandCandidates
        ? { testCommandCandidates }
        : existing?.testCommandCandidates
          ? { testCommandCandidates: existing.testCommandCandidates }
          : {}),
      ...(lintCommandCandidates
        ? { lintCommandCandidates }
        : existing?.lintCommandCandidates
          ? { lintCommandCandidates: existing.lintCommandCandidates }
          : {}),
      ...(lintOnly ? { lintOnly: true } : {}),
      ...(repoConfirm ? { repoConfirm } : {}),
      ...(!testCommandCandidates && existing?.testCommandLoadFailed ? { testCommandLoadFailed: true } : {}),
      ...(existing?.repoHygiene ? { repoHygiene: true } : {}),
      ...(commitPush || existing?.commitPush ? { commitPush: true } : {}),
      ...((commitPush && subject["id"] === "hooks") || existing?.commitPushHooks ? { commitPushHooks: true } : {}),
      ...((commitPush && subject["commit"] === false) || existing?.commitPushOnly ? { commitPushOnly: true } : {}),
      ...(hookFiles ? { hookFiles } : existing?.hookFiles ? { hookFiles: existing.hookFiles } : {}),
      ...(hookCommands ? { hookCommands } : existing?.hookCommands ? { hookCommands: existing.hookCommands } : {}),
      ...(hookOpaque !== undefined ? { hookOpaque } : existing?.hookOpaque !== undefined ? { hookOpaque: existing.hookOpaque } : {}),
      ...(hookLevel !== undefined ? { hookLevel } : existing?.hookLevel !== undefined ? { hookLevel: existing.hookLevel } : {}),
      ...(blockedInstallHosts
        ? { blockedInstallHosts }
        : existing?.blockedInstallHosts
          ? { blockedInstallHosts: existing.blockedInstallHosts }
          : {}),
      ...(blockedInstallDefaultScope ? { blockedInstallDefaultScope } : {}),
      ...(blockedInstallUpstreamProxy ? { blockedInstallUpstreamProxy } : {}),
    };
  }

  /**
   * Loads confirmed workflow task items (`task.inbox`). One read per filter at a time: a call
   * while one runs joins it, and it reads once more after, so every caller sees a read that
   * started after its call.
   */
  refreshTasks(opts: TaskRefresh = {}): Promise<LawhDecision[]> {
    const key = `${opts.state ?? "all"}|${opts.workflowId ?? ""}`;
    const live = this.state.live;
    const running = this.taskRefreshes.get(key);
    if (running && running.live === live) {
      running.again = true;
      return running.done;
    }
    const epoch = this.epoch;
    const entry = { again: false, live, done: Promise.resolve<LawhDecision[]>([]) };
    entry.done = (async () => {
      try {
        let out: LawhDecision[];
        for (;;) {
          entry.again = false;
          try {
            out = await this.readTasks(opts, live);
          } catch (err) {
            if (entry.again && epoch === this.epoch && live === this.state.live) continue;
            throw err;
          }
          if (!entry.again || epoch !== this.epoch || live !== this.state.live) return out;
        }
      } finally {
        if (this.taskRefreshes.get(key) === entry) this.taskRefreshes.delete(key);
      }
    })();
    this.taskRefreshes.set(key, entry);
    return entry.done;
  }

  private readonly taskRefreshes = new Map<string, { again: boolean; live: DaemonState["live"]; done: Promise<LawhDecision[]> }>();
  /** Test command loads running, by workflow; `stop()` cancels them (and their waits). */
  private readonly testCommandLoads = new Map<string, { token: symbol; cancel: () => void }>();

  /** The test command cards of a workflow still waiting for their commands. */
  private testCommandCardsWaiting(workflowId: string): LawhDecision[] {
    return this.state.decisions.filter(
      (d) =>
        d.workflowId === workflowId &&
        d.taskKind === "test_command" &&
        d.status === "pending" &&
        d.lawhStatus !== "withdrawn" &&
        d.testCommandCandidates === undefined,
    );
  }

  /**
   * Loads a test command card's commands (`task.inbox` for its workflow; events never carry
   * them), retrying twice. When that fails the card says so: the person may try again, or type
   * a command.
   */
  async loadTestCommandCandidates(workflowId: string): Promise<void> {
    if (this.testCommandLoads.has(workflowId) || !this.transport) return;
    const epoch = this.epoch;
    const token = Symbol(workflowId);
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let wake: (() => void) | null = null;
    this.testCommandLoads.set(workflowId, {
      token,
      cancel: () => {
        cancelled = true;
        if (timer !== null) clearTimeout(timer);
        wake?.();
      },
    });
    const live = () => !cancelled && epoch === this.epoch && this.transport !== null;
    try {
      for (const d of this.testCommandCardsWaiting(workflowId)) if (d.testCommandLoadFailed) this.upsertConfirmedDecision({ ...d, testCommandLoadFailed: false });
      for (const delay of TEST_COMMAND_RETRY_MS) {
        if (delay) {
          await new Promise<void>((r) => {
            wake = r;
            timer = setTimeout(r, delay);
          });
          timer = null;
          wake = null;
        }
        if (!live()) return;
        try {
          await this.refreshTasks({ state: "pending", workflowId });
        } catch {
          continue;
        }
        if (!live() || !this.testCommandCardsWaiting(workflowId).length) return;
      }
      if (!live()) return;
      for (const d of this.testCommandCardsWaiting(workflowId)) this.upsertConfirmedDecision({ ...d, testCommandLoadFailed: true });
    } finally {
      if (this.testCommandLoads.get(workflowId)?.token === token) this.testCommandLoads.delete(workflowId);
    }
  }

  private async readTasks(opts: TaskRefresh, live: DaemonState["live"]): Promise<LawhDecision[]> {
    const epoch = this.epoch;
    const raw = await this.request("daemon_call", {
      op: {
        op: "task_inbox",
        state: opts.state ?? "all",
        ...(opts.workflowId ? { workflow_id: opts.workflowId } : {}),
        limit: 200,
      },
    });
    // A read from before a stop, restart, or live reconnect describes another session.
    if (epoch !== this.epoch || live !== this.state.live) return [];
    const out: LawhDecision[] = [];
    for (const row of arr(obj(raw)["tasks"])) {
      const id = sOrNull(obj(row)["task_id"]);
      const existing = id ? this.state.decisions.find((d) => d.id === id) : undefined;
      const normalized = this.normalizeTaskItem(row, existing);
      if (!normalized) continue;
      // A read that saw the task before it was answered, withdrawn or revised never brings
      // the older card back.
      const older =
        existing &&
        ((existing.taskRevision ?? 0) > (normalized.taskRevision ?? 0) ||
          (existing.status === "decided" && normalized.status === "pending"));
      if (older) {
        out.push(existing);
        continue;
      }
      this.upsertConfirmedDecision(normalized);
      out.push(normalized);
    }
    return out;
  }

  /** Loads the underlying document body for a document-acceptance task decision. */
  async loadDecisionDocument(decisionId: string): Promise<Record<string, unknown> | null> {
    let current = this.state.decisions.find((d) => d.id === decisionId);
    if (current?.documentBody) return current.documentBody;
    if ((!current || !current.documentId) && this.isTaskDecision(decisionId, current)) {
      await this.refreshTasks().catch(() => {});
      current = this.state.decisions.find((d) => d.id === decisionId);
    }
    const docId = current?.documentId;
    if (!current || !docId) return null;
    const epoch = this.epoch;
    const live = this.state.live;
    const raw = await this.request("daemon_call", { op: { op: "document_get", document_id: docId } });
    if (epoch !== this.epoch || live !== this.state.live) return null;
    // The decision may have been answered or revised while the document was loading.
    current = this.state.decisions.find((d) => d.id === decisionId);
    if (!current || current.documentId !== docId) return null;
    if (current.documentBody) return current.documentBody;
    const env = obj(obj(raw)["envelope"]);
    const body = env["body"];
    if (!body || typeof body !== "object" || Array.isArray(body)) return null;
    const bodyObj = body as Record<string, unknown>;
    const docType = sOrNull(env["documentType"]) ?? sOrNull(env["document_type"]) ?? current.documentType ?? null;
    this.upsertConfirmedDecision({
      ...current,
      documentBody: bodyObj,
      ...(docType ? { documentType: docType } : {}),
    });
    return bodyObj;
  }

  private async answerTaskDecision(
    decisionId: string,
    optionId: string,
    opts: {
      notes?: string;
      idempotencyKey?: string;
      answers?: { questionId: string; answer: string }[];
      lintCommand?: string;
      repoChoice?: "confirm" | "other" | "local_only";
      repo?: string;
      rememberLocalOnly?: boolean;
      allowInstallHosts?: { host: string; port?: number; scope?: "project" | "computer" }[];
      runUnconfined?: boolean;
    },
  ): Promise<DecisionAnswerResult> {
    // An agent's question offers its own options (`option_<n>`): answered as accept + choice.
    const agentChoice = /^option_\d{1,2}$/.test(optionId) ? optionId : null;
    const plain =
      optionId === "accept" || optionId === "request_revision" || optionId === "reject" || optionId === "escalate" || optionId === "retry"
        ? optionId
        : null;
    const response = agentChoice ? "accept" : plain;
    if (!response) {
      return { state: "denied", code: "TASK.INVALID_OPTION", reason: i18n.t("decision.notRecorded", { state: "denied" }) };
    }
    let current = this.state.decisions.find((d) => d.id === decisionId);
    if (!current || current.taskRevision === undefined) {
      try {
        await this.refreshTasks();
      } catch (e) {
        const t = toTransportError(e);
        return { state: t.code === "DAEMON.CLOSED" || t.code === "DAEMON.TIMEOUT" || t.code === "DAEMON.IO" ? "unknown" : "denied", code: t.code, reason: t.message };
      }
      current = this.state.decisions.find((d) => d.id === decisionId);
    }
    if (!current || current.taskRevision === undefined) {
      return { state: "denied", code: "TASK.NOT_FOUND", reason: i18n.t("decision.notFound") };
    }
    if (response === "escalate" && current.computerOnly) {
      return { state: "denied", code: "TASK.INVALID_OPTION", reason: i18n.t("decision.notRecorded", { state: "denied" }) };
    }
    const note = opts.notes?.trim() ? opts.notes.trim() : undefined;
    try {
      const raw = await this.request("daemon_call", {
        op: {
          op: "task_respond",
          task_id: decisionId,
          expected_revision: current.taskRevision,
          response,
          ...(agentChoice ? { choice: agentChoice } : {}),
          ...(response === "accept" && opts.answers?.length ? { answers: opts.answers } : {}),
          // Sent whenever the card offered lint: empty, the person cleared it (declined).
          ...(opts.lintCommand !== undefined ? { lint_command: opts.lintCommand.trim() } : {}),
          ...(opts.repoChoice ? { repo_choice: opts.repoChoice } : {}),
          ...(opts.repo ? { repo: opts.repo.trim() } : {}),
          ...(opts.rememberLocalOnly !== undefined ? { remember_local_only: opts.rememberLocalOnly } : {}),
          ...(response === "accept" && opts.allowInstallHosts?.length ? { allow_install_hosts: opts.allowInstallHosts } : {}),
          ...(response === "accept" && opts.runUnconfined ? { run_unconfined: true } : {}),
          ...(opts.idempotencyKey ? { command_id: opts.idempotencyKey } : {}),
          ...(optionId === "escalate" ? (note ? { reason: note } : {}) : note ? { feedback: note } : {}),
        },
      });
      // Every `task.respond` reply carries the answered task (`tasks.rs` `task_respond_from`).
      const confirmed = this.normalizeTaskItem(obj(raw)["task"], current)!;
      this.upsertConfirmedDecision(confirmed);
      const escalationTask = obj(raw)["escalation_task"];
      if (escalationTask) {
        const escId = sOrNull(obj(escalationTask)["task_id"]);
        const escExisting = escId ? this.state.decisions.find((d) => d.id === escId) : undefined;
        const normalizedEsc = this.normalizeTaskItem(escalationTask, escExisting);
        if (normalizedEsc) this.upsertConfirmedDecision(normalizedEsc);
      }
      const notice =
        sOrNull(obj(raw)["notice"]) ??
        sOrNull(obj(obj(raw)["mismatch"])["message"]) ??
        undefined;
      if (notice) {
        this.decisionNotice = notice;
      }
      return {
        state: "committed",
        // "Try again" keeps the same card open until a reviewer is available.
        settled: confirmed.status === "decided",
        decision: confirmed,
        ...(notice ? { notice } : {}),
      };
    } catch (e) {
      const t = toTransportError(e);
      if (t.code === "DAEMON.CONFLICT") {
        await this.refreshTasks().catch(() => {});
        return { state: "conflict", code: t.code, reason: t.message };
      }
      if (t.code === "DAEMON.CLOSED" || t.code === "DAEMON.TIMEOUT" || t.code === "DAEMON.IO") {
        return { state: "unknown", code: t.code, reason: t.message };
      }
      return { state: "denied", code: t.code, reason: t.message };
    }
  }

  /**
   * Submits a human answer: workflow task items route through `task.respond`, while
   * Reading Room decisions route through `lawh.decision_answer` (CAS on revision +
   * expected_seq). Never updates UI state optimistically — confirmed state comes
   * strictly from the daemon's response or events.
   */
  async answerDecision(
    decisionId: string,
    optionId: string,
    opts: {
      notes?: string;
      idempotencyKey?: string;
      answers?: { questionId: string; answer: string }[];
      lintCommand?: string;
      repoChoice?: "confirm" | "other" | "local_only";
      repo?: string;
      rememberLocalOnly?: boolean;
      allowInstallHosts?: { host: string; port?: number; scope?: "project" | "computer" }[];
      runUnconfined?: boolean;
    } = {},
  ): Promise<DecisionAnswerResult> {
    let current = this.state.decisions.find((d) => d.id === decisionId);
    if (this.isTaskDecision(decisionId, current)) {
      return this.answerTaskDecision(decisionId, optionId, opts);
    }
    if (!current || current.revision === undefined || current.answerSeq === undefined) {
      try {
        await this.refreshDecisions();
      } catch (e) {
        const t = toTransportError(e);
        return { state: t.code === "DAEMON.CLOSED" || t.code === "DAEMON.TIMEOUT" || t.code === "DAEMON.IO" ? "unknown" : "denied", code: t.code, reason: t.message };
      }
      current = this.state.decisions.find((d) => d.id === decisionId);
    }
    if (!current || current.revision === undefined || current.answerSeq === undefined) {
      return { state: "denied", code: "LAWH.NOT_FOUND", reason: i18n.t("decision.notFound") };
    }
    try {
      const raw = await this.request("daemon_call", {
        op: {
          op: "lawh_decision_answer",
          decision_id: decisionId,
          revision: current.revision,
          option_id: optionId,
          expected_seq: current.answerSeq,
          ...(opts.notes ? { notes: opts.notes } : {}),
          ...(opts.idempotencyKey ? { idempotency_key: opts.idempotencyKey } : {}),
          ...(current.workspace ? { workspace: current.workspace } : {}),
        },
      });
      const confirmed = normalizeLawhDecision(raw, current);
      if (confirmed) this.upsertConfirmedDecision(confirmed);
      return {
        state: "committed",
        settled: b(obj(raw)["settled"]),
        ...(confirmed ? { decision: confirmed } : {}),
      };
    } catch (e) {
      const t = toTransportError(e);
      if (t.code === "DAEMON.CONFLICT") {
        await this.refreshDecisions().catch(() => {});
        return { state: "conflict", code: t.code, reason: t.message };
      }
      if (t.code === "DAEMON.CLOSED" || t.code === "DAEMON.TIMEOUT" || t.code === "DAEMON.IO") {
        return { state: "unknown", code: t.code, reason: t.message };
      }
      return { state: "denied", code: t.code, reason: t.message };
    }
  }

  choices = $state<ModelChoice[]>([]);
  private configGeneration = 0;
  private studioRead = 0;

  async loadStudio(): Promise<void> {
    const read = ++this.studioRead;
    const [resolved, accounts, provenance] = await Promise.all([
      this.call({op: "config_resolve"}), this.call({op: "provider_account_list"}), this.call({op:"config_provenance", path:"config.studio.preset"}), this.readAutonomy(),
    ]);
    const config = asStudioConfig(obj(resolved)["studio"]);
    if (!config) throw new Error("Could not read saved settings.");
    const choices = modelChoices(accounts);
    for (const kind of TASK_KINDS) {
      config.tasks[kind] = [...new Set(config.tasks[kind].flatMap(key => {
        const matches = choices.filter(choice => choice.legacyKey === key);
        return matches.length ? matches.map(choice => choice.key) : [key];
      }))];
    }
    if (obj(provenance)["winning_layer"] === "builtin") {
      const effective = obj(await this.call({op:"routing_order_get", role:"implementer"}));
      if (effective["automatic"] === true) {
        const chain = obj(effective["chain"]);
        const keys = arr(chain["entries"]).map(obj).flatMap(entry => {
          const choice = choices.find(c => c.instance_id === entry["instance_id"] && c.model === entry["model"]);
          return choice ? [choice.key] : [];
        });
        if (keys.length) {
          config.preset = "custom";
          for (const kind of TASK_KINDS) config.tasks[kind] = [...new Set(keys)];
          config.switching.failoverAtPct = Number(obj(chain["policy"])["preemptive_threshold_pct"]);
        }
      }
    }
    if (read !== this.studioRead) return;
    this.choices = choices;
    this.configGeneration = Number(obj(resolved)["generation"]);
    this.state.config = config;
    void this.loadChatProvider();
  }

  async applyConfig(config: StudioConfig, revision: number, editorText: string): Promise<void> {
    const issues = validateConfig(config, this.choices);
    if (issues.length) throw new Error(issues.map(i => i.message).join("\n"));
    const validation = normalizeValidation(await this.call({op: "config_validate", json: true,
      content: JSON.stringify({config: {autonomy: config.autonomy, studio: config}}, null, 2)}));
    if (!validation.valid) {
      const { lines } = parseToml(editorText);
      throw new Error(validation.diagnostics.map(d => {
        const key = d.path.replace(/^config\.(studio\.)?/, "").replace(/[A-Z]/g, c => "_" + c.toLowerCase());
        const line = lines[key] ?? d.line;
        return `${line ? "L" + line + " " : ""}${key}: ${d.message}`;
      }).join("\n"));
    }
    const before = obj(await this.call({op: "config_resolve"}));
    const generation = this.configGeneration;
    if (before["generation"] !== generation) throw new Error("Settings changed. Reopen Settings to review the latest values.");
    const previous = this.state.config;
    // Who does each kind of work (and its allow / deny rules) is saved only on the Roles page.
    // Settings changes only how switching works (saved even before anything is ranked).
    const changedSwitching = JSON.stringify(config.switching) !== JSON.stringify(previous.switching);
    const saved: string[] = [];
    try {
      if (changedSwitching) {
        // Switching settings only: never resends rankings.
        await this.call({
          op: "routing_switching_set",
          expected_revision: revision,
          threshold: config.switching.failoverAtPct,
          within_tier: config.switching.autoWithinTier,
          switch_back: config.switching.autoReturnOnRecovery,
        });
        saved.push(i18n.t("settings.switchingSaved"));
      }
      if (config.autonomy !== this.state.autonomy) {
        await this.setAutonomy(config.autonomy, "settings");
        saved.push(i18n.t("dial.title"));
      }
      await this.call({op: "config_set_local", path: "config.studio", value: config, expected_generation: generation});
      saved.push(i18n.t("routing.preferences"));
      await this.loadStudio();
    } catch (e) {
      if (!saved.length) throw e;
      throw new Error(i18n.t("routing.partial", { saved: saved.join(", "), reason: toTransportError(e).message }));
    }
  }

  focusTask(taskId: string, projectId: string): Promise<Receipt> {
    return this.request("task_focus", { taskId, projectId });
  }

  subThread(id: string | null): SubThread | null {
    return id ? (this.state.subThreads.find((s) => s.id === id) ?? null) : null;
  }
}

/** False for an account that is signed out, being removed, out of quota, cooling down, or
 * can't run with its tool as installed. */
function canRunNow(account: Record<string, unknown>): boolean {
  const state = s(account["state"]);
  const status = s(account["status"]);
  return state !== "auth_required" && state !== "sign_out_pending" && state !== "removed" && status !== "exhausted" && status !== "cooldown" && status !== "cannot_run";
}

/** The turn's options as the daemon takes them; undefined (not `{}`) when none is set. */
function pickOptions(pick: ChatModelPick | null | undefined): TurnOptions | undefined {
  const options = pick?.options;
  if (!options || (!options.reasoning_effort && typeof options.fast_mode !== "boolean")) return undefined;
  return options;
}

/** The app-wide singleton. */
export const daemon = new DaemonStore();
