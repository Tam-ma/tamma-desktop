/**
 * Typed wire contract between the Svelte UI, the Tauri host (`src-tauri/src/ipc.rs`,
 * `daemon_link.rs`) and `tammad`. Shell types mirror the Rust serde shapes exactly.
 * Daemon types are the UI-side projection: built from committed DCB events when
 * attached to a live `tammad` (`lib/stores/projection.ts`).
 */
import type { ConfigChange, StudioConfig } from "../config/studio";
import type { DaemonOp } from "./daemon-ops";
import type { Checkpoint } from "../inspect/pr";
import type { ContextWindow } from "../usage/limits";
import type { UsageRecord } from "../usage/model";
import type {
  BlocksV1CardModel,
  BlocksV1EndReportModel,
  LastAnswerButtonState,
} from "../workflows/blocks-v1";

// ---------------------------------------------------------------------------
// Shell (native host) types — mirror src-tauri/src/{ipc,lifecycle,deep_link}.rs
// ---------------------------------------------------------------------------

export type LifecycleState =
  | "starting"
  | "connecting"
  | "ready"
  | "background"
  | "closing"
  | "detached"
  | "daemon_draining"
  | "daemon_stopping"
  | "failed";

export type CloseBehavior = "background" | "quit" | "platform";

export type MenuAction =
  | "add_project"
  | "open"
  | "new_workflow"
  | "inbox"
  | "command_palette"
  | "check_updates"
  | "settings"
  | "open_in_terminal"
  | "quit_ui";

export interface NewWorkflowPrefill {
  repo?: string;
  issue?: string;
  workflow?: string;
  prompt?: string;
  provider?: string;
  autonomy?: number;
  source?: string;
}

export type DeepLinkRoute =
  | { route: "new"; prefill: NewWorkflowPrefill }
  | { route: "workflow"; workflowId: string; view: "thread" | "pr"; cursor?: number; tab?: "thread" | "pr" | "diff" | "lawh" | "terminal" }
  | { route: "inbox"; decisionId?: string }
  | { route: "decision"; decisionId: string }
  | { route: "pair"; sessionId: string }
  | { route: "settings" };

export interface ShellInfo {
  appVersion: string;
  platform: string;
  eventChannel: string;
  closeBehavior: CloseBehavior;
  lifecycle: LifecycleState;
  experimental?: string[];
}

/** Negotiated identity of a live tammad (mirrors `daemon_link::DaemonInfo`). */
export interface DaemonInfo {
  name: string;
  version: string;
  protocol: string;
  storeId: string;
  /** Committed head at negotiation — a decimal string (seqs never lose precision). */
  head: string;
  endpointSource: "pid_file" | "default";
  pid: number | null;
  features: string[];
  /** True when Tamma Desktop authenticated its per-launch capability session on this daemon. */
  userSessionVerified?: boolean;
}

/** The background service as Settings shows it (mirrors `daemon_service::ServiceInfo`), from the live connection only. No paths or accounts. */
export interface ServiceInfo {
  /** This app is connected to a service that answers. */
  connected: boolean;
  /** This app holds its user session. */
  sessionLive: boolean;
  /** Tamma Desktop launched it (false: the command line); null when unknown. */
  launchedByApp: boolean | null;
  version: string | null;
  appVersion: string;
  /** Same version and build as this app; null when no service answered. */
  matchesApp: boolean | null;
  uptimeMs: number | null;
}

export type RestartDaemonOutcome =
  | { outcome: "needs_confirm"; activeCount: number }
  | { outcome: "restarted"; daemon: DaemonInfo };

export interface DaemonStatus {
  connected: boolean;
  endpoint: string;
  endpointPresent: boolean;
  reason: string | null;
  /** Stable `START.*` code whenever `reason` is set (see `welcome/start-error.ts`). */
  errorCode?: string | null;
  /** For `START.FOLDER_ACCESS` only: the configured folder macOS refused. Shown on screen, nowhere else. */
  errorFolder?: string | null;
  /** Where the link stands; `stopped` once automatic restarts reached their limit (`START.STOPPED`). */
  phase?: "connected" | "starting" | "disconnected" | "stopped";
  lifecycle: LifecycleState;
  daemon: DaemonInfo | null;
}

/** A committed tammad event exactly as `tamma_core::StoredEvent` serializes it. */
export interface StoredEvent {
  seq: string;
  event_id: string;
  type: string;
  schema_version: number;
  recorded_at: string;
  correlation_id: string;
  causation_id?: string;
  command_id?: string;
  payload: Record<string, unknown> | null;
  tags: { key: string; value: string }[];
}

export type LiveConnectionState = "connected" | "draining" | "disconnected";

export type ExternalTarget = { kind: "url"; url: string } | { kind: "simulator" };

// ---------------------------------------------------------------------------
// Daemon projection types
// ---------------------------------------------------------------------------

export type ProjectStatus = "running" | "waiting_decision" | "idle";

export interface PrPill {
  number: number;
  state: "draft" | "open" | "merged" | "closed";
  checks: "passing" | "failing" | "pending";
  url: string;
}

export interface Project {
  registered?: boolean;
  id: string;
  name: string;
  /** Optional known repository root path (for relativizing edit approval paths). */
  repoPath?: string;
  /** Project-less scratch workspace (promotable later, D5-2). */
  scratch: boolean;
  /** Whether the project's folder has Git (unknown until Tamma says). */
  git?: boolean;
  branch: string | null;
  pr: PrPill | null;
  status: ProjectStatus;
  currentTask: string;
  activeSubThreads: number;
  pendingDecisions: number;
  /** The latest unanswered chat.ask, keyed by its thread row id. */
  pendingQuestion?: {
    id: string;
    text: string;
    at: number;
  };
  /** Manually flagged by the user; never auto-hidden. */
  completed: boolean;
}

export type SenderKind = "user" | "agent" | "system";

/** A durable thread message (`thread.messages` / DB row) with sender provenance. */
export interface ThreadMessage {
  id: string;
  threadId: string;
  text: string;
  at: number;
  ordinal?: number;
  mode?: "queue" | "steer" | "auto" | string;
  senderKind: SenderKind;
  senderThreadId?: string | null;
  senderAttemptId?: string | null;
  senderThreadTitle?: string | null;
  hop: number;
}

/** Local catalog settings under `agents.messaging` (`config.set_local`). */
export interface AgentMessagingSettings {
  enabled: boolean;
  crossProject: boolean;
}

export const DEFAULT_AGENT_MESSAGING_SETTINGS: AgentMessagingSettings = {
  enabled: true,
  crossProject: false,
};

/** Tamma's chat ran out of usage: the account, when it resets, and the account it may switch
 *  to (`provider.routing.switch.accept`). Account ids only; labels come from the usage store. */
export interface ChatQuotaOffer {
  workflowId: string;
  accountId: string;
  window: string | null;
  resetsAt: number | null;
  /** `offerId`: the offer's id; accepting names it, so only this offer is taken. */
  switchTo: { offerId: string; instanceId: string; model: string } | null;
}

/** What happens next for a run's note that lists accounts (`quota.hint`). */
export type ProviderStatusHint = "stopped" | "waiting_auto" | "waiting_manual";

/**
 * One account in a stopped turn's per-account list (`quota.accounts`): why it can't run now
 * and when it resets, if known. `provider` is the product ("Claude"), so the chat groups by it.
 */
export interface ProviderStatusEntry {
  accountId: string;
  provider: string;
  name: string;
  /** `out`, `cannot_run` (with `code`), `sign_in`, `unreachable`, `model_unavailable`, `budget`, `off`, `near` or `unavailable`. */
  state: string;
  /** Why a `cannot_run` account can't run (`billing_past_due`, `subscription_unusable`, …). */
  code: string | null;
  /** Why, in the daemon's own words, when it says more than `state` (which file to correct). */
  detail?: string | null;
  resetsAt: number | null;
}

export interface AskQuestionItem {
  id: string;
  text: string;
  options: string[];
}

export interface ChatAttachmentInput {
  name: string;
  content: string;
  mime_type?: string;
}

export interface MessageAttachment {
  id: string;
  name: string;
  sizeBytes: number;
  lineCount: number;
  preview?: string | null;
  /** Full text kept locally on the optimistic echo for instant preview before/after replay. */
  content?: string | null;
}

export interface MessageItem {
  kind: "message";
  failure?: string | null;
  quota?: ChatQuotaOffer | null;
  /** No account could answer: every account and why (the hub's per-account list). */
  accounts?: ProviderStatusEntry[] | null;
  /** What happens next, for a run's note that lists `accounts` (`quota.hint`): stopped
   * (press Continue), waiting_auto (goes on by itself) or waiting_manual (press Try again).
   * Absent for a chat reply. */
  accountsHint?: ProviderStatusHint | null;
  /** The Tamma AI run whose question this note announces (`tamma_ai.waiting`): the thread
   *  shows that run's open questions under the note, answerable in place. */
  brainRunId?: string | null;
  /** Generated run.fixing notice. Keep the source text for locale changes. */
  repairNotice?: boolean;
  /** True when the notice tells the person Tamma needs an update (shows Update button). */
  updateRequired?: boolean;
  /** Run id of an active `run.update_required_waiting` notice (settled when the run moves on or cancels). */
  updateWaitingRunId?: string;
  id: string;
  role: "user" | "orc" | "system";
  author: string;
  text: string;
  attachments?: MessageAttachment[];
  at: number;
  streaming: boolean;
  /** True when Tamma posted this message via `chat.ask` (interactive question card). */
  asks?: boolean;
  /** Optional suggested answers for a single-question `chat.ask` card. */
  askOptions?: string[];
  /** Optional structured multi-question items on a `chat.ask` card. */
  askQuestions?: AskQuestionItem[];
  /** Person's answer attached to this question card so Q&A stays together on one card. */
  answeredText?: string | null;
  answeredAt?: number | null;
  /** Set on the person's reply message when it answered an open question card (`asks: true`). */
  replyToAskId?: string | null;
  /** Written before Tamma asked its latest question, so it is no answer to it. */
  beforeQuestion?: boolean;
  senderKind?: SenderKind;
  senderThreadId?: string | null;
  senderAttemptId?: string | null;
  senderThreadTitle?: string | null;
  hop?: number;
}

export interface AgentMessageSentItem {
  kind: "agent_sent";
  id: string;
  fromThreadId: string;
  toThreadId: string;
  toThreadTitle?: string | null;
  messageId: string;
  mode: "auto" | "queue" | "steer" | string;
  outcome: "queued" | "steered" | string;
  at: number;
}

export interface AgentWaitItem {
  kind: "agent_wait";
  id: string;
  fromThreadId: string;
  targetThreadId: string;
  targetThreadTitle?: string | null;
  status: "waiting" | "finished" | "timed_out";
  timedOut?: boolean;
  at: number;
  finishedAt?: number;
}

export interface DividerItem {
  kind: "divider";
  id: string;
  taskId: string;
  label: string;
  at: number;
}

/** A direct user↔sub-thread exchange, silently mirrored into `orc`'s context. */
export interface InterventionItem {
  kind: "intervention";
  id: string;
  subThreadId: string;
  agent: string;
  userText: string;
  agentReply: string;
  at: number;
  /** True unless the user explicitly mentioned `@orc` (or it escalated). */
  silent: boolean;
  orcTokens: number;
}

export interface DecisionItem {
  kind: "decision";
  id: string;
  decisionId: string;
  title: string;
  severity: "normal" | "always_escalate";
  at: number;
}

export type ReviewKind = "plan" | "diff";
export interface ReviewItem {
  kind: "review"; id: string; workflowId: string; reviewKind: ReviewKind; version: string; at: number;
}

export type CompletionVerdict = "all_done" | "done_with_outside_checks" | "not_finished" | "ready_to_merge";

export type CompletionNextAction =
  | "rerun_tests"
  | "address_review"
  | "continue"
  | "answer_decision"
  | "merge_branch";

export interface CompletionCheck {
  id: string;
  ok: boolean;
  reason: string;
  /** The work a failing check found still open, by name (plan tasks, requested items) or criterion id. */
  open?: string[];
  /** Why, for a failure this app explains itself (`PROJECT.GIT_PROGRAMS`). */
  code?: string;
}

export interface CompletionAskedItem {
  text: string;
  done: boolean;
  cannotCheckHere?: boolean;
  dependency?: string;
  limitation?: string;
  reason?: string;
}

export interface CompletionCannotCheckHereItem {
  text: string;
  dependency?: string;
  limitation?: string;
  reason: string;
}

export interface CompletionNextStep {
  label: string;
  action: CompletionNextAction;
  /** The plain git command for `merge_branch`. */
  command?: string;
}

/** Work that waits on its `tamma/` branch for the person to merge it. */
export interface ReadyToMerge {
  branch: string;
  command: string;
  message: string;
}

export interface RunCompletionItem {
  kind: "completion";
  id: string;
  workflowId: string;
  projectId: string | null;
  verdict: CompletionVerdict;
  checks: CompletionCheck[];
  askedItems: CompletionAskedItem[];
  missingItems?: string[];
  cannotCheckHere?: CompletionCannotCheckHereItem[];
  summary: string;
  nextStep: CompletionNextStep | null;
  readyToMerge?: ReadyToMerge | null;
  /** The run moved on after this check (it resumed, started again or ended), so its next step no longer waits on the person. */
  closed?: boolean;
  /** Check ids explicitly overridden by a person ("Accept as is"). */
  overriddenChecks?: string[];
  at: number;
}

export type PeerMessageStatus =
  | "pending_approval"
  | "queued_offline"
  | "sent"
  | "acked"
  | "replied"
  | "timed_out"
  | "rejected";

export interface PeerMessageItem {
  kind: "peer_message";
  id: string;
  messageId: string;
  direction: "inbound" | "outbound";
  fromProjectId: string;
  fromComputer: string;
  toProjectId: string;
  toComputer: string;
  remote: boolean;
  status: PeerMessageStatus;
  metadataKeys: string[];
  text?: string | null;
  reply?: string | null;
  at: number;
}

export interface BlocksV1CardItem {
  kind: "blocks_v1_card";
  id: string;
  runId: string;
  card: BlocksV1CardModel;
  lastAnswerState?: LastAnswerButtonState;
  at: number;
}

export interface BlocksV1EndReportItem {
  kind: "blocks_v1_end_report";
  id: string;
  runId: string;
  report: BlocksV1EndReportModel;
  at: number;
}

export type OrcItem =
  | ReviewItem
  | RunCompletionItem
  | { kind: "activity"; id: string; at: number; label: string; projectId: string; proposalId: string | null; details: string[]; runId: string | null }
  | MessageItem
  | DividerItem
  | InterventionItem
  | DecisionItem
  | AgentMessageSentItem
  | AgentWaitItem
  | PeerMessageItem
  | BlocksV1CardItem
  | BlocksV1EndReportItem;

export type SubThreadStatus = "running" | "waiting" | "error" | "done";

export interface SubThreadLine {
  id: string;
  who: "agent" | "user" | "tool";
  text: string;
  at: number;
  senderKind?: SenderKind;
  senderThreadId?: string | null;
  senderAttemptId?: string | null;
  senderThreadTitle?: string | null;
  hop?: number;
}

export interface SubThreadMeta {
  workflowId?: string;
  parentThreadId?: string;
  isLead?: boolean;
  failure?: { code: string; message: string; details: unknown };
  workflowStage?: boolean;
  id: string;
  projectId: string;
  agent: string;
  title: string;
  status: SubThreadStatus;
}

export interface SubThread extends SubThreadMeta {
  lines: SubThreadLine[];
}

export type WorkflowRunStatus =
  | "running"
  | "waiting"
  | "escalated"
  | "completed"
  | "dry_run_completed"
  | "failed"
  | "cancelled"
  | "rejected";

export interface WorkflowStageState {
  stageId: string;
  title: string;
  status: SubThreadStatus;
  documentId?: string;
  failure?: { code: string; message: string; details: unknown };
}

/** The latest agent commit for a project (`REPO.COMMIT_PUSH.RECORDED`): an outcome and counts, never paths or the message. */
export interface CommitPushState {
  /** `committed` · `pushed` · `nothing-to-commit` · `blocked-secret` · `waiting-approval` · `declined` · `failed`. */
  outcome: string;
  workflowId: string;
  /** Secret files the check found by name. */
  secret: number;
  /** Staged files in the commit. */
  files: number;
  push: boolean;
}

/** The latest repository check for a project: an outcome and counts, never paths. */
export interface RepoHygieneState {
  /** `clean` · `fixed` · `needs-you` · `secret-tracked-rotate` · `failed` · `running`. */
  outcome: string;
  secret: number;
  generated: number;
  local: number;
  trackedSecret: number;
  /** Secrets removed from git that the person hasn't marked as replaced yet. */
  secretToReplace: number;
  rulesAdded: number;
  filesUntracked: number;
  /** The run, while it waits for an OK (for Show changes). */
  workflowId: string | null;
}

/**
 * What started a run (`origin` on every `WORKFLOW.*` run event): a schedule, Tamma's
 * repository check when a project was added or opened, an agent's commit or push, Tamma for
 * the person's request (`orchestrator`), or any other caller (`direct`).
 */
export type RunOrigin = "schedule" | "project_added" | "project_opened" | "agent" | "orchestrator" | "direct";

export interface WorkflowRunState {
  workflowId: string;
  projectId: string;
  definitionId: string | null;
  issueId: string | null;
  source?: "local" | "tamma_ai";
  /** Absent for events from before runs named their origin. */
  origin?: RunOrigin;
  status: WorkflowRunStatus;
  currentStageId: string | null;
  stages: Record<string, WorkflowStageState>;
  failure?: { code: string; message: string; details: unknown };
  reason?: string;
  /**
   * A heavy step held at the load gate because this computer is busy: the limits it waits on
   * (`memory`, `heavy_steps.build`…), and the line the project showed for it. Cleared when the
   * step leaves the gate.
   */
  waitingForMachine?: { limits: string[]; shown?: string };
  /**
   * Waiting to start its next coding or debug run (`run`) because Tamma's flow store turned a
   * flow it needs off, or (`store`) because the store cannot be read (`unreadable`: Tamma keeps
   * trying), its address cannot be used (`address`), or Tamma could not connect to it at all
   * (`client`), so whether the flow is on again is not known. The person can cancel it.
   */
  /** `store`: why it waits, when not a flow turned off: the store can't be read (`unreadable`),
   * its address or client can't be used, its switch for a flow is not a boolean (`switch`), or a
   * reason this app does not know (`other`, never read as turned off). */
  waitingForFlow?: { run: "coding" | "debug"; store?: "unreadable" | "address" | "client" | "switch" | "other" };
  /** Waiting for an account's usage to reset (every account for the step is out). */
  waitingForLimits?: { accounts: string[]; accountIds?: string[]; resumesAt: number | null; canAutoCheck?: boolean };
  /**
   * Waiting only on its own coding (or debug) run, which works on its own: busy, not waiting
   * on you. The step is the one it was on when the run started waiting (the coding run's own
   * card follows it).
   */
  codingWait?: { kind: string; step: string | null };
  /** Provider turns share a sub-thread across repairs. Bound each delegation to its own start. */
  delegatedAttempts?: Partial<Record<"coding" | "debug", { runId: string | null; startedAt?: number }>>;
  /** Its coding (or debug) run asks you something: the run waits on you until you answer. */
  codingAsks?: { kind: string; step: string | null };
  /** Its coding (or debug) run stopped on a failed call and nothing runs it: resume the run. */
  codingStalled?: { kind: string; step: string | null; updateRequired?: true };
  /** Its question (a stopped run's card) is held for the Orchestrator: not yours yet, it works. */
  heldForOrchestrator?: boolean;
  updatedAt: number;
}

export interface QuotaState {
  provider: string;
  account: string;
  /** null = unknown while probing; never a fake number. */
  sessionPct: number | null;
  weeklyPct: number | null;
  level: "ok" | "warn" | "critical" | "unknown";
}

export interface DecisionOption {
  id: string;
  label: string;
  detail?: string;
  votes: number;
  recommended?: boolean;
}

/** One command a project's git hook would run, as the hooks question lists it (local only). */
export interface HookCommand {
  /** The git hook, e.g. `pre-commit`. */
  hook: string;
  /** The command as written. */
  command: string;
  /** Its level from the command map. */
  level: number;
}

export interface LawhDecision {
  id: string;
  projectId: string;
  title: string;
  summary: string;
  /** The redacted command a command-approval gate wants to run (local paths shown on this computer). */
  command?: string;
  /** Number of trailing characters omitted when `command` was cut to fit the display limit. */
  commandTruncated?: number;
  url: string;
  status: "pending" | "decided";
  at: number;
  severity: "normal" | "always_escalate";
  options: DecisionOption[];
  /** The option this user voted for (votes are revisable until locked). */
  myVote: string | null;
  /** Set once the decision is locked; final. */
  lockedOption: string | null;
  /** What the person wrote with their answer (a reply, feedback or reason), once decided. */
  answerNote?: string | null;
  /** Signed Lawh content URL (opaque-origin sandbox frame); absent until published. */
  contentUrl?: string | null;
  /** Agreeing deciders required before the decision can lock (multi-decider). */
  quorum?: number;
  /** Who locked it, on which surface and when (CAS winner) — rendered on conflicts. */
  decidedBy?: { who: string; surface: string; at: number } | null;
  /** Autonomy context ("why me") from the inbox projection — data, never client prose. */
  context?: string | null;
  /** Lawh decision revision for compare-and-swap (`lawh.decision_answer`). */
  revision?: number;
  /** Last confirmed answer sequence for compare-and-swap (`lawh.decision_answer`). */
  answerSeq?: number;
  /** Lawh page id holding this decision. */
  pageId?: string;
  /** Manifest decision key within the page. */
  key?: string;
  /** Optional workspace id/slug when outside the personal workspace. */
  workspace?: string;
  /** Underlying Lawh decision lifecycle state. */
  lawhStatus?: "open" | "answered" | "stale" | "withdrawn";
  /** Origin of this decision: `"task"` (workflow gate via `task.respond`) or `"lawh"`. */
  source?: "lawh" | "task";
  /** Workflow task gate kind when `source === "task"`. */
  taskKind?: "acceptance" | "clarification" | "action" | "escalation" | "governance_change" | "peer_message" | "reviewer" | "help" | "test_command" | "repo_confirm" | "asked_drop";
  /** Workflow task subject kind (e.g. `"requirements"`, `"document"`, `"not_done"`). */
  subjectKind?: string;
  notDone?: boolean;
  /** Present only for a not-done subject, even before its open work is loaded. */
  notDoneChecks?: string[];
  /** True when the not-done card offers "Accept as is" to override failing checks. */
  notDoneAcceptAsIs?: boolean;
  /** A not-done run's failing checks and the work each found open, by name (task inbox only). */
  notDoneOpen?: import("../workflows/not-done").NotDoneOpenWork[];
  /** Workflow task revision for `task.respond` compare-and-swap. */
  taskRevision?: number;
  /** Workflow id associated with a task item. */
  workflowId?: string;
  /** Document id attached to a document-acceptance task. */
  documentId?: string | null;
  /** Document type wire key (e.g. `"plan"`, `"test-plan"`). */
  documentType?: string | null;
  /** A repository check's suggested fixes (Show changes loads the file list locally). */
  repoHygiene?: boolean;
  /** An agent's commit or push that waits for the person (after the staged-secret check). */
  commitPush?: boolean;
  /** That question is whether to run the repo's hooks for the agent (they run outside a sandbox). */
  commitPushHooks?: boolean;
  /** An agent's push with nothing to commit (the check covered the commits to push). */
  commitPushOnly?: boolean;
  /** The changed hook files, by name: read from the task inbox, never carried in events. */
  hookFiles?: string[];
  /** What the hooks would run, command by command, with each one's level: read from the task inbox only. */
  hookCommands?: HookCommand[];
  /** How many parts of the hook setup Tamma couldn't resolve. */
  hookOpaque?: number;
  /** The level the hooks question asks at: the highest of the commands. */
  hookLevel?: number;
  /** Document body rendered directly inside the decision view. */
  documentBody?: Record<string, unknown> | null;
  /** Map of internal plan step IDs to their human-readable titles. */
  stepTitles?: Record<string, string>;
  /** True when this decision card represents an escalated ("Needs you") workflow gate. */
  escalated?: boolean;
  /** True when this decision card can only be approved on this computer (never escalated further). */
  computerOnly?: boolean;
  /** True when this decision card asks to run an unconfined project check for the rest of the run. */
  unconfinedCheck?: boolean;
  /** Context supplied by the task, including evidence available only through the local inbox. */
  escalation?: import("../lawh/escalation").EscalationContext;
  /**
   * A test command card's suggested commands (found from the project's files), as typed text.
   * Undefined until loaded from the task inbox (events never carry them); `[]` when none were found.
   */
  testCommandCandidates?: string[];
  /**
   * A test command card's lint command found in the project's files (`subject.lint_candidates`),
   * offered while the project has no confirmed one. Undefined until loaded; `[]` when none is offered.
   */
  lintCommandCandidates?: string[];
  /** A pre-start repository confirmation card's suggested push target (`host`, `repo`, `projectId`). */
  repoConfirm?: { host: string; repo: string; projectId: string };
  /** A test command card asking about the project's lint command only (its test command is confirmed). */
  lintOnly?: boolean;
  /** A test command card whose commands could not be loaded (after retries): the person may retry or type one. */
  testCommandLoadFailed?: boolean;
  /** A clarification task's open questions, each answered in its own field. */
  questions?: { id: string; text: string; impact: string | null }[];
  /** Blocked package install sites on a `deps_install_blocked` card (desktop-local inbox only). */
  blockedInstallHosts?: BlockedInstallHostEntry[];
  /** Default scope (`"project"` | `"computer"`) for allowing blocked install sites on this card. */
  blockedInstallDefaultScope?: "project" | "computer";
  /** True when a corporate outbound proxy was detected while direct upstream connects failed. */
  blockedInstallUpstreamProxy?: boolean;
}

export type BlockedInstallReason =
  | "host_not_allowed"
  | "port_not_allowed"
  | "plain_http_not_allowed"
  | "private_address"
  | "unallowable_address"
  | "tamma_port";

export interface BlockedInstallHostEntry {
  host: string;
  port: number;
  reason: BlockedInstallReason;
  canAllow: boolean;
  requester?: string;
}

// -- Policy (D6-2) -------------------------------------------------------------

export type PolicySurface = "desktop" | "status-bar" | "welcome" | "settings";

/** One audited `POLICY.AUTONOMY.CHANGED` (old → new, which surface made it). */
export interface PolicyChange {
  id: string;
  at: number;
  old: number | null;
  new: number;
  surface: string;
  actor: string;
}

/**
 * Action-catalog read model row: the dial level from which an always-escalate
 * class is permitted. `at: null` = the hard floor (never auto-approved).
 */
export interface ActionClassThreshold {
  actionClass: string;
  label: string;
  at: number | null;
  /** `document`: accepting a kind of document; listed apart from other actions. */
  kind?: "action" | "document";
}

// -- Providers & quotas (D6-4 / D9-4) ----------------------------------------

export type AccountStatus = "active" | "standby" | "exhausted" | "cooldown";

/** One usage window. `pct: null` = unknown (hatched), never a fake zero. */
export interface UsageMeter {
  pct: number | null;
  resetsAt: number | null;
  observedAt: number | null;
}

export interface ProviderAccount {
  subscriptionCompany?: string;
  id: string;
  provider: string;
  account: string;
  plan: string;
  status: AccountStatus;
  /** Provider-reported, real time (rate-limit headers / usage API). */
  live: UsageMeter;
  /** Inferred from local usage logs when the provider reports nothing. */
  passive: UsageMeter;
  /** The plan's hard cap for the billing window. */
  planCap: { used: number; cap: number; unit: string } | null;
  /** Model ids (`provider/model`) this account can serve. */
  models: string[];
  /** When the account runs out and comes back (the hub's `limits`). */
  limit?: import("../usage/limits").AccountLimit | null;
}

export interface ModelTier {
  id: string;
  label: string;
  models: string[];
}

export type FailoverReason = "preemptive" | "exhausted" | "recovered" | "manual" | "error" | "restrictions_unenforced";

export interface FailoverEntry {
  id: string;
  at: number;
  from: string;
  to: string;
  reason: FailoverReason;
  task: string;
  /** The work that moved, when the event names it: one switch is one entry per work. */
  workflowId?: string;
  /** The task's context was handed to the new account (`CONTEXT_HANDOFF.PREPARE.SUCCEEDED`). */
  carried?: boolean;
}

// -- Tasks (Linear / GitHub / Jira intake) -----------------------------------

export type TaskStatus = "backlog" | "todo" | "in_progress" | "in_review" | "done";
export type TaskPriority = "urgent" | "high" | "medium" | "low" | "none";

export interface TaskItem {
  id: string;
  title: string;
  status: TaskStatus;
  priority: TaskPriority;
  milestoneId: string | null;
  projectId: string | null;
  source: "linear" | "github" | "jira";
  url: string;
  assignee: string | null;
  labels: string[];
}

export interface Milestone {
  id: string;
  name: string;
  projectId: string | null;
  targetDate: string | null;
  /** 0–1 */
  progress: number;
}

// -- Turn-scoped diffs (D5-4) -------------------------------------------------

export interface DiffLine {
  id: string;
  kind: "hunk" | "ctx" | "add" | "del";
  oldNo: number | null;
  newNo: number | null;
  text: string;
}

export interface DiffFile {
  path: string;
  status: "added" | "modified" | "deleted" | "renamed";
  additions: number;
  deletions: number;
  lines: DiffLine[];
}

export interface TurnDiff {
  id: string;
  projectId: string;
  scope: "turn" | "task";
  label: string;
  at: number;
  files: DiffFile[];
}

// -- Config Studio ------------------------------------------------------------

export interface ConfigProposal {
  id: string;
  prompt: string;
  summary: string;
  changes: ConfigChange[];
  config: StudioConfig;
  notUnderstood: string[];
  status: "pending" | "applied" | "dismissed";
  at: number;
}

export interface PreviewState {
  url: string;
  port: number;
  status: "starting" | "ready" | "stopped";
}

export interface SimulatorState {
  name: string;
  platform: "ios" | "android";
  status: "booting" | "booted" | "shutdown";
}

export interface DaemonSnapshot {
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
  config: StudioConfig;
  proposals: ConfigProposal[];
  tasks: TaskItem[];
  milestones: Milestone[];
  diffs: TurnDiff[];
  /** Per-turn token usage history (Usage tab). */
  usage: UsageRecord[];
  /** Sealed / open turn checkpoints (D5-4 restore list). */
  checkpoints: Checkpoint[];
  /** Active thread context window, when the provider reports it. */
  context: ContextWindow | null;
  /** D4 action-catalog thresholds (dial tick marks + effect summary source). */
  actionCatalog?: ActionClassThreshold[];
  /** Audited dial changes, newest last. */
  policyHistory?: PolicyChange[];
  /** Latest completion-check verdict per workflow id (`WORKFLOW.COMPLETION.CHECKED`). */
  completions?: Record<string, RunCompletionItem>;
}

/** Command receipts are honest: the UI only reflects committed state from events. */
export interface Receipt {
  commandId: string;
  state: "committed" | "denied" | "unknown";
  reason?: string;
}

// ---------------------------------------------------------------------------
// The single multiplexed event union (daemon + `shell.*` host events)
// ---------------------------------------------------------------------------

export type DaemonEvent =
  | { kind: "snapshot"; snapshot: DaemonSnapshot }
  | { kind: "project.upsert"; project: Project }
  | { kind: "orc.item"; projectId: string; item: OrcItem }
  | { kind: "orc.delta"; projectId: string; itemId: string; text: string; done: boolean }
  | { kind: "subthread.upsert"; subThread: SubThreadMeta }
  | { kind: "subthread.line"; subThreadId: string; line: SubThreadLine }
  | { kind: "steer.mirrored"; projectId: string; card: InterventionItem }
  | { kind: "quota"; quota: QuotaState }
  | { kind: "autonomy"; value: number }
  | { kind: "policy.changed"; change: PolicyChange }
  | { kind: "lawh.decision"; decision: LawhDecision }
  | { kind: "preview.started"; preview: PreviewState }
  | { kind: "simulator.booted"; simulator: SimulatorState }
  | { kind: "account.upsert"; account: ProviderAccount }
  | { kind: "failover"; entry: FailoverEntry }
  | { kind: "config"; config: StudioConfig }
  | { kind: "config.proposal"; proposal: ConfigProposal }
  | { kind: "task.upsert"; task: TaskItem }
  | { kind: "diff"; diff: TurnDiff }
  | {
      kind: "thread.message.queued";
      threadId: string;
      projectId?: string;
      messageId: string;
      text?: string;
      mode?: string;
      senderKind?: SenderKind;
      senderThreadId?: string | null;
      senderAttemptId?: string | null;
      senderThreadTitle?: string | null;
      hop?: number;
      at?: number;
    }
  | {
      kind: "thread.steer.applied";
      threadId: string;
      projectId?: string;
      steerId: string;
      text?: string;
      senderKind?: SenderKind;
      senderThreadId?: string | null;
      senderAttemptId?: string | null;
      senderThreadTitle?: string | null;
      hop?: number;
      at?: number;
    }
  | {
      kind: "thread.agent_message.sent";
      fromThreadId: string;
      toThreadId: string;
      fromThreadTitle?: string;
      toThreadTitle?: string;
      messageId: string;
      mode: string;
      outcome: string;
      at?: number;
    }
  | {
      kind: "thread.agent_wait.started";
      id?: string;
      fromThreadId: string;
      targetThreadId: string;
      targetThreadTitle?: string;
      at?: number;
    }
  | {
      kind: "thread.agent_wait.finished";
      id?: string;
      fromThreadId: string;
      targetThreadId: string;
      targetThreadTitle?: string;
      timedOut: boolean;
      at?: number;
    }
  | { kind: "tammad.connection"; state: LiveConnectionState; daemon?: DaemonInfo; reason?: string; code?: string }
  | { kind: "tammad.events"; events: StoredEvent[]; highWater: string; reset: boolean; replay?: boolean }
  | { kind: "shell.lifecycle"; state: LifecycleState }
  | { kind: "shell.deep_link"; route: DeepLinkRoute; requiresConfirmation: boolean }
  | { kind: "shell.deep_link_rejected"; code: string; message: string }
  | { kind: "shell.quit_prompt"; count: number }
  /** The window went to the background: the quit prompt is no longer wanted. */
  | { kind: "shell.quit_prompt_closed" }
  | { kind: "shell.thread"; id: string }
  | { kind: "shell.project_drop"; tokens: string[] }
  | { kind: "shell.menu"; action: MenuAction }
  | { kind: "shell.clone_progress"; requestId: string; phase: ClonePhase; percent: number | null };

export type DaemonEventKind = DaemonEvent["kind"];

// ---------------------------------------------------------------------------
// Typed command map
// ---------------------------------------------------------------------------

type NoArgs = Record<string, never>;

export interface GhCliStatus {
  available: boolean;
  loggedIn: boolean;
  login: string | null;
  host: string;
}

export interface SystemToolDetection {
  id: string;
  binaryName: string;
  installed: boolean;
  binaryPath?: string | null;
  checkedAtMs: number;
}

export interface CliInstallTarget {
  id: string;
  label: string;
  description: string;
}

export interface CliInstallStatus {
  platform: string;
  bundledAvailable: boolean;
  bundledPath: string | null;
  installed: boolean;
  installedPath: string | null;
  onPath: boolean;
  pathHint: string | null;
  targetOptions: CliInstallTarget[];
}

export interface CliInstallResult {
  installed: boolean;
  installedPath: string;
  onPath: boolean;
  pathHint: string | null;
  message: string;
}

/** A clone's step, from git's progress output (Add project). */
export type ClonePhase = "connecting" | "counting" | "compressing" | "receiving" | "resolving" | "checkout";

/** Where New project and Clone make folders (Settings › Projects). */
export interface ProjectsRoot {
  path: string;
  isDefault: boolean;
}

/** The folder a New project or Clone makes (or made). */
export interface ProjectTarget {
  path: string;
}

export interface FocusMainWindowResult {
  focused: boolean;
  attentionRequested: boolean;
}

export interface CommandMap {
  // Native host commands (src-tauri/src/ipc.rs)
  shell_info: { args: NoArgs; result: ShellInfo };
  /** `reportOnly` (the status bar's heartbeat) never connects or starts the service. */
  daemon_status: { args: { reportOnly?: boolean }; result: DaemonStatus };
  validate_deep_link: { args: { url: string }; result: DaemonEvent };
  quit_ui: { args: { choice?: "quit" | "background" | "cancel" }; result: null };
  open_external: { args: { url: string }; result: null };
  open_externally: { args: { target: ExternalTarget }; result: null };
  focus_main_window: { args: NoArgs; result: FocusMainWindowResult };
  set_close_behavior: { args: { behavior: CloseBehavior }; result: CloseBehavior };
  // Add project: New project and Clone (src-tauri/src/project_create.rs)
  projects_root_get: { args: NoArgs; result: ProjectsRoot };
  projects_root_set: { args: { path: string | null }; result: ProjectsRoot };
  projects_root_pick: { args: NoArgs; result: ProjectsRoot | null };
  project_new_preview: { args: { name: string }; result: ProjectTarget };
  project_clone_preview: { args: { url: string }; result: ProjectTarget };
  project_create: { args: { name: string }; result: ProjectTarget };
  project_clone: { args: { url: string; requestId: string }; result: ProjectTarget };
  project_clone_cancel: { args: { requestId: string }; result: boolean };
  // GitHub CLI detection & consent-gated sign-in (src-tauri/src/connectors.rs)
  gh_cli_status: { args: { host?: string }; result: GhCliStatus };
  connector_connect_gh_cli: { args: { confirmed: boolean; host?: string; accountId?: string }; result: unknown };
  // Non-provider system tool detection (src-tauri/src/system_tools.rs)
  detect_system_tools: { args: { tools?: string[] }; result: SystemToolDetection[] };
  // Settings command-line tool installer (src-tauri/src/cli_install.rs)
  cli_install_status: { args: NoArgs; result: CliInstallStatus };
  cli_install: { args: { target?: string; confirmed: boolean }; result: CliInstallResult };
  // Live tammad bridge (src-tauri/src/daemon_link.rs)
  daemon_attach: { args: NoArgs; result: DaemonInfo };
  daemon_restart: { args: { confirmed: boolean }; result: RestartDaemonOutcome };
  daemon_service_info: { args: NoArgs; result: ServiceInfo };
  // tammad commands: each submits ONE typed DCB event live
  set_project_completed: { args: { projectId: string; completed: boolean }; result: Receipt };
  task_focus: { args: { taskId: string; projectId: string }; result: Receipt };
  // Closed typed read/act ops (src-tauri/src/daemon_ops.rs): one fixed tammad method each
  daemon_call: { args: { op: DaemonOp }; result: unknown };
}

export type CommandName = keyof CommandMap;
export type CommandArgs<K extends CommandName> = CommandMap[K]["args"];
export type CommandResult<K extends CommandName> = CommandMap[K]["result"];

export const SHELL_COMMANDS = [
  "shell_info",
  "daemon_status",
  "validate_deep_link",
  "quit_ui",
  "open_external",
  "open_externally",
  "focus_main_window",
  "set_close_behavior",
  "projects_root_get",
  "projects_root_set",
  "projects_root_pick",
  "project_new_preview",
  "project_clone_preview",
  "project_create",
  "project_clone",
  "project_clone_cancel",
  "gh_cli_status",
  "connector_connect_gh_cli",
  "detect_system_tools",
  "cli_install_status",
  "cli_install",
  "daemon_attach",
  "daemon_restart",
  "daemon_service_info",
] as const satisfies readonly CommandName[];

/** Daemon-backed commands; routed to tammad when connected. */
export const DAEMON_COMMANDS = [
  "set_project_completed",
  "task_focus",
  "daemon_call",
] as const satisfies readonly CommandName[];

export const AUTONOMY_MIN = 0;
export const AUTONOMY_MAX = 100;
