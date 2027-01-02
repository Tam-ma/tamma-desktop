/**
 * Live projection: committed tammad DCB events (`StoredEvent`) → UI state.
 *
 * The daemon is an event store; this is the desktop's read model over it.
 * Each recognised `AGGREGATE.ACTION.STATUS` type maps to one state change;
 * unknown types are kept only in the raw DCB log (never misinterpreted).
 * Payloads are untrusted JSON: every field is type-checked before use.
 */
import { isStatusAnswerRun } from "../workflows/status-answer-run";
import { commandText } from "../lawh/test-command";
import { DEFAULT_CONFIG, ROLES, TASK_KINDS, validateConfig, type StudioConfig } from "../config/studio";
import { guidanceFor } from "../brain/tamma-ai";
import { en, type MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import { formatStatusLabel } from "../workflows/completion";
import { plainNotDoneSummary, plainNotDoneTitle, readFailedChecks } from "../workflows/not-done";
import { clarificationQuestions } from "../lawh/clarification";
import { isOpaqueId } from "../lawh/document-view";
import { escalationTitle, readEscalation } from "../lawh/escalation";
import {
  DEFAULT_AGENT_MESSAGING_SETTINGS,
  type AccountStatus,
  type AskQuestionItem,
  type ChatQuotaOffer,
  type ProviderStatusEntry,
  type ProviderStatusHint,
  type CompletionAskedItem,
  type CompletionCannotCheckHereItem,
  type CompletionCheck,
  type CompletionNextAction,
  type CompletionNextStep,
  type CompletionVerdict,
  type ReadyToMerge,
  type DecisionOption,
  type FailoverEntry,
  type FailoverReason,
  type LawhDecision,
  type MessageAttachment,
  type OrcItem,
  type PeerMessageItem,
  type PeerMessageStatus,
  type Project,
  type ProviderAccount,
  type RunCompletionItem,
  type SenderKind,
  type StoredEvent,
  type SubThreadMeta,
  type SubThreadStatus,
  type TaskItem,
  type TaskPriority,
  type TaskStatus,
  type UsageMeter,
  type RunOrigin,
  type WorkflowRunState,
  type WorkflowRunStatus,
} from "../ipc/types";
import { obj } from "../ipc/daemon-ops";
import { checkpointFromEvent } from "../inspect/pr";
import { formatResetTime, normalizeLimit } from "../usage/limits";
import {
  DEFAULT_REMOTE_TRANSPORT_SETTINGS,
  type DeviceStatus,
  type RemoteRouteKind,
} from "../devices/model";
import {
  DECISION_MODES,
  defaultFastDecisionSettings,
  type DecisionAnswer,
  type DecisionEvaluationRecord,
  type DecisionMode,
} from "../decisions/fast-decisions";
import {
  MAX_CHECKPOINTS,
  MAX_DECISION_EVALUATIONS,
  MAX_USAGE_RECORDS,
  recordAgentMessageInbound,
  recordAgentMessageSent,
  recordAgentWaitFinished,
  recordAgentWaitStarted,
  recordDeviceAccessRestored,
  recordDeviceAccessRevoked,
  recordDevicePairingApproved,
  recordDevicePairingRemoved,
  recordDevicePairingRequested,
  recordDeviceSessionStarted,
  recordPolicyChange,
  recordRepoHygiene,
  recordCommitPush,
  recordRemoteRouteSelected,
  placeNewRow,
  REPOS_DISCOVER_FLOW,
  type DaemonState,
  type Effect,
} from "./reducer";

/** Event types the desktop projects (documented contract for tammad producers). */
export const PROJECTED_TYPES = [
  "DOCUMENT.REVIEW.RECORDED",
  "DOCUMENT.PRODUCE.RECORDED",
  "PROJECT.REGISTRATION.RECORDED",
  "PROJECT.REGISTRATION.REMOVED",
  "PROJECT.COMPLETION.FLAGGED",
  "PROJECT.JEV_REASONING.CHANGED",
  "REPO.HYGIENE.RECORDED",
  "REPO.COMMIT_PUSH.RECORDED",
  "ORC.MESSAGE.SUBMITTED",
  "ORC.MESSAGE.APPENDED",
  "ORC.PEER.APPROVAL_REQUIRED",
  "ORC.PEER.QUEUED",
  "ORC.PEER.SENT",
  "ORC.PEER.RECEIVED",
  "ORC.PEER.REPLIED",
  "ORC.PEER.TIMED_OUT",
  "ORC.PEER.REJECTED",
  "ORC.TOOL.COMPLETED", "ORC.TOOL.APPROVAL_REQUIRED", "ORC.TOOL.DENIED", "ORC.TOOL.FAILED",
  "ORC.WORK.NOT_STARTED", "ORC.START.DISMISSED", "ORC.QUEUE.CHANGED",
  "ORC.BUILTIN_TOOL.COMPLETED", "ORC.TRIGGER.RECEIVED", "ORC.TRIGGER.INTERRUPTED",
  "ORC.FOCUS.REQUESTED",
  "SUBTHREAD.SPAWN.RECORDED",
  "SUBTHREAD.STATUS.CHANGED",
  "SUBTHREAD.OUTPUT.APPENDED",
  "SUBTHREAD.STEER.SUBMITTED",
  "SUBTHREAD.STEER.REPLIED",
  "THREAD.ROLE.UPDATED",
  "THREAD.MESSAGE.QUEUED",
  "THREAD.STEER.APPLIED",
  "THREAD.NOTICE.RECORDED",
  "THREAD.AGENT_MESSAGE.SENT",
  "THREAD.AGENT_WAIT.STARTED",
  "THREAD.AGENT_WAIT.FINISHED",
  "POLICY.AUTONOMY.CHANGED",
  "PROVIDER.ACCOUNT.LOGIN_COMPLETED",
  "PROVIDER.QUOTA.UPDATED",
  "PROVIDER.QUOTA.EXHAUSTED",
  "PROVIDER.FAILOVER.SWITCHED",
  "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
  "PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED",
  "CONTEXT_HANDOFF.PREPARE.SUCCEEDED",
  "PROVIDER.QUOTA.RECOVERED",
  "PROVIDER.LIMIT.NOTICE",
  "PROVIDER.ACCOUNT.TOOLS_HIDDEN",
  "LAWH.DECISION.PUBLISHED",
  "LAWH.DECISION.LOCKED",
  "TASK.GATE.CANCELLED",
  "READING_ROOM.DECISION.REVISED",
  "READING_ROOM.ANSWER.RECORDED",
  "READING_ROOM.DECISION.SETTLED",
  "CONFIG.CHANGE.APPLIED",
  "CONFIG.PROPOSAL.PUBLISHED",
  "TASK.ISSUE.SYNCED",
  "WORKSPACE.DIFF.CAPTURED",
  "PREVIEW.SERVER.STARTED",
  "SIMULATOR.DEVICE.BOOTED",
  "PROVIDER_RUN.FINISH.SUCCEEDED",
  "PROVIDER_RUN.FINISH.FAILED",
  "REQUIREMENTS.RUN.STARTED",
  "REQUIREMENTS.RUN.STEPPED",
  "REQUIREMENTS.RUN.WAITING",
  "REQUIREMENTS.RUN.ANSWERED",
  "REQUIREMENTS.RUN.COMPLETED",
  "REQUIREMENTS.RUN.ESCALATED",
  "REQUIREMENTS.RUN.HALTED",
  "REQUIREMENTS.RUN.CANCELLED",
  "REQUIREMENTS.RUN.STALLED",
  "REQUIREMENTS.ROUTE.ASKED",
  "REQUIREMENTS.ROUTE.RESOLVED",
  "DEVRUN.RUN.STARTED",
  "DEVRUN.RUN.STEPPED",
  "DEVRUN.RUN.WAITING",
  "DEVRUN.RUN.ANSWERED",
  "DEVRUN.RUN.COMPLETED",
  "DEVRUN.RUN.ESCALATED",
  "DEVRUN.RUN.HALTED",
  "DEVRUN.RUN.CANCELLED",
  "DEVRUN.RUN.STALLED",
  "DEVRUN.RUN.RETRIED",
  "DEVRUN.HANDOFF.STARTED",
  "WORKFLOW.RUN.STARTED",
  "WORKFLOW.RUN.WAITING",
  "WORKFLOW.RUN.ESCALATED",
  "WORKFLOW.RUN.RESUMED",
  "WORKFLOW.RUN.COMPLETED",
  "WORKFLOW.RUN.FAILED",
  "WORKFLOW.RUN.CANCELLED",
  "WORKFLOW.RUN.REJECTED",
  "WORKFLOW.STAGE.COMPLETED",
  "WORKFLOW.STAGE.FAILED",
  "WORKFLOW.EFFECT.COMPLETED",
  "WORKFLOW.VISUAL_VERIFY.COMPLETED",
  "WORKFLOW.COMPLETION.CHECKED",
  "WORKFLOW.COMPLETION.OVERRIDDEN",
  "PROVIDER_RUN.TURN.STREAMED",
  "THREAD.MESSAGE.DELIVERED",
  "CHECKPOINT.CAPTURE.SUCCEEDED",
  "CHECKPOINT.RESTORE.SUCCEEDED",
  "DEVICE.PAIRING.REQUESTED",
  "DEVICE.PAIRING.APPROVED",
  "DEVICE.PAIRING.REJECTED",
  "DEVICE.PAIRING.EXPIRED",
  "DEVICE.SESSION.STARTED",
  "DEVICE.ACCESS.REVOKED",
  "DEVICE.ACCESS.RESTORED",
  "REMOTE.INVITATION.CREATED",
  "REMOTE.ROUTE.SELECTED",
  "DECISION.EVALUATE.COMPLETED",
  "PROVIDER_FAILOVER.SELECT.SUCCEEDED",
] as const;

/** Raw events kept for the DCB log view; projections hold the real state. */
export const MAX_DCB_LOG = 500;

/** Compare decimal seq strings without losing precision. */
/** Why work waiting on a flow (`gate: "flow_off"`) waits on the store itself, by the event's `reason`:
 * the store can't be read, its address or client can't be used, or its switch for the flow is
 * not a boolean (`flow_switch_unreadable`, never said to be turned off). */
const FLOW_STORE_WAITS: Record<string, "unreadable" | "address" | "client" | "switch"> = {
  flow_store_unreadable: "unreadable",
  flow_store_address_unusable: "address",
  flow_store_client_unusable: "client",
  flow_switch_unreadable: "switch",
};

/** What `waitingForFlow.store` is for a flow wait's `reason`: none for a flow turned off (or an
 * event from before reasons were sent), and `other` for a reason this app does not know, which is
 * never read as turned off. */
function flowWaitStore(reason: string | null): "unreadable" | "address" | "client" | "switch" | "other" | undefined {
  if (reason === null || reason === "flow_turned_off") return undefined;
  return FLOW_STORE_WAITS[reason] ?? "other";
}

export function seqGreater(a: string, b: string): boolean {
  const x = a.replace(/^0+(?=\d)/, "");
  const y = b.replace(/^0+(?=\d)/, "");
  return x.length !== y.length ? x.length > y.length : x > y;
}

/** The cards of a failed start by the daemon's closed code (`ORC.START.*`). */
const START_FAILURES = new Map<string, { label: MessageKey; detail: MessageKey }>([
  ["ORC.START.BAD_ARGUMENTS", { label: "chat.startRefused.label", detail: "chat.startRefused.detail" }],
  ["ORC.START.NO_FOLDER", { label: "chat.startNoFolder.label", detail: "chat.startNoFolder.detail" }],
]);

/** A start Tamma's turn did not make for a reason other than the person's settings (#529). */
const START_REFUSALS = new Map<string, { label: MessageKey; detail: MessageKey }>([
  ["WORKFLOW.START.REQUIREMENTS_OPEN", { label: "chat.startRequirementsOpen.label", detail: "chat.startRequirementsOpen.detail" }],
]);

/** Why a turn that meant to start work ended with none started and none waiting on you. */
const NOT_STARTED_DETAILS = new Map<string, MessageKey>([
  ["refused", "chat.notStarted.refused"],
  ["failed", "chat.notStarted.failed"],
  ["denied", "chat.notStarted.denied"],
  ["not_called", "chat.notStarted.notCalled"],
]);

const TOOL_ACTIVITY: Record<string, string> = {
  "workflow.list": "Tamma looked up available flows",
  "workflow.start": "Tamma started work",
  "workflow.status": "Tamma checked progress",
  "task.inbox": "Tamma checked pending decisions",
  "document.lineage": "Tamma checked related documents",
  "schedule.list": "Tamma checked schedules",
  "governance.dial.get": "Tamma checked your autonomy settings",
  "provider.accounts": "Tamma checked your AI accounts",
  "workflow.cancel": "Tamma stopped a request",
  "workflow.answer": "Tamma answered a question its work asked",
  "workflow.ask_person": "Tamma asked you about its work",
  "schedule.run_now": "Tamma started a scheduled request",
};

/** Tamma's built-in tools, as "<who> <did what>". */
const BUILTIN_ACTIVITY: Record<string, string> = {
  "issue.read": "read an issue",
  "issue.update": "updated an issue",
  "issue.create": "created an issue",
  "issue.find": "looked for issues to work on",
  "issue.work": "started work on an issue",
  "watch.file": "started watching project files",
  "watch.alert": "started watching issues or alerts",
  "wake.schedule": "scheduled a wake-up",
  "watch.list": "checked its watchers",
  "watch.cancel": "cancelled a watcher",
  "providers.limits": "checked account limits",
  "providers.models": "checked available models",
  "chat.history": "read project chat history",
  "thread.history": "read thread history",
};
for (const [tool, did] of Object.entries(BUILTIN_ACTIVITY)) TOOL_ACTIVITY[tool] = `Tamma ${did}`;

const WAKE_REASON: Record<string, string> = {
  wake: "Scheduled wake-up",
  file: "Watched files changed",
  alert: "Watched issues or alerts changed",
  "run.failed": "Work hit an issue, so Tamma is picking the next step",
};

type Payload = Record<string, unknown>;
const str = (p: Payload, k: string): string | null => (typeof p[k] === "string" && (p[k] as string).length > 0 ? (p[k] as string) : null);
const num = (p: Payload, k: string): number | null => (typeof p[k] === "number" && Number.isFinite(p[k]) ? (p[k] as number) : null);
const bool = (p: Payload, k: string): boolean | null => (typeof p[k] === "boolean" ? (p[k] as boolean) : null);
const strList = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
const oneOf = <T extends string>(v: unknown, allowed: readonly T[]): T | null =>
  typeof v === "string" && (allowed as readonly string[]).includes(v) ? (v as T) : null;

/** The quota notice an out-of-usage chat reply carries (`ORC.MESSAGE.APPENDED.quota`). */
/** A stopped turn's per-account list (`quota.accounts`), in ranking order; `[]` when none. */
export function parseProviderStatus(v: unknown): ProviderStatusEntry[] {
  if (!v || typeof v !== "object" || Array.isArray(v)) return [];
  const list = (v as Payload)["accounts"];
  if (!Array.isArray(list)) return [];
  return list.flatMap((x): ProviderStatusEntry[] => {
    if (!x || typeof x !== "object" || Array.isArray(x)) return [];
    const a = x as Payload;
    const accountId = str(a, "account_id");
    const state = str(a, "state");
    if (!accountId || !state) return [];
    return [{ accountId, provider: str(a, "provider") ?? "", name: str(a, "name") ?? accountId, state, code: str(a, "code"), detail: str(a, "detail"), resetsAt: num(a, "resets_at_ms") }];
  });
}

/** What happens next for a run's note that lists accounts (`quota.hint`); `null` for a chat reply. */
export function providerStatusHint(v: unknown): ProviderStatusHint | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  return oneOf((v as Payload)["hint"], ["stopped", "waiting_auto", "waiting_manual"] as const);
}

export function parseQuotaOffer(v: unknown): ChatQuotaOffer | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const q = v as Payload;
  const workflowId = str(q, "workflow_id");
  const accountId = str(q, "account_id");
  if (!workflowId || !accountId) return null;
  const to = q["switch_to"] && typeof q["switch_to"] === "object" ? (q["switch_to"] as Payload) : null;
  const instanceId = to ? str(to, "instance_id") : null;
  const offerId = to ? str(to, "offer_id") : null;
  return {
    workflowId,
    accountId,
    window: str(q, "window"),
    resetsAt: num(q, "resets_at_ms"),
    switchTo:
      instanceId && offerId
        ? { offerId, instanceId, model: (to && typeof to["model"] === "string" ? to["model"] : "") as string }
        : null,
  };
}

/** An account named in a provider notice (`providerHealth.account` / `fallback` / `to`). */
function healthAccount(v: unknown): string | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const a = v as Payload;
  return formatAccountDisplayName(str(a, "provider"), str(a, "account")) || str(a, "accountId");
}

const NO_SANDBOX_REASONS = new Set([
  "unsupported_os",
  "startup_failed",
  "tool_unsupported",
  "turn_setup_failed",
]);

/** Renders a `THREAD.NOTICE` event in the person's language when its kind is known. */
export function threadNoticeText(p: Payload): string | null {
  const kind = str(p, "kind");
  if (kind === "no_sandbox") {
    const reason = str(p, "reason");
    if (reason && NO_SANDBOX_REASONS.has(reason)) {
      if (p["asksBeforeActions"] === false) {
        if (reason === "tool_unsupported") return i18n.t("threadNotice.noSandbox.toolNoApproval");
        return str(p, "text");
      }
      return i18n.t(`threadNotice.noSandbox.${reason}` as "threadNotice.noSandbox.unsupported_os");
    }
  }
  if (kind === "project_settings_left_out") {
    const files = Array.isArray(p["files"])
      ? p["files"].filter((f): f is string => typeof f === "string" && f.length > 0).join(", ")
      : "";
    if (files) {
      const parts = [i18n.t("threadNotice.projectSettingsLeftOut", { files })];
      if (p["hasParentMcp"] === true) {
        parts.push(i18n.t("threadNotice.projectSettingsLeftOut.parentMcp"));
      }
      if (p["hasLocalClaudeMcp"] === true) {
        parts.push(i18n.t("threadNotice.projectSettingsLeftOut.localMcp"));
      }
      if (p["hasClaudeMdImports"] === true) {
        parts.push(i18n.t("threadNotice.projectSettingsLeftOut.claudeMdImports"));
      }
      return parts.join(" ");
    }
  }
  return str(p, "text");
}

/**
 * The Orchestrator's provider notice (`ORC.MESSAGE.APPENDED.providerHealth`) in the person's
 * language and local time: what happened to the account and what Tamma does about it. `null`
 * when it is not one (the message's own `text` is shown).
 */
export function providerHealthText(v: unknown): string | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const h = v as Payload;
  const account = healthAccount(h["account"]);
  if (!account) return null;
  const fallback = healthAccount(h["fallback"]);
  const resetsAt = num(h, "resetsAt");
  const event = str(h, "event");
  const action = (issue: "out" | "sign_in" | "unreachable" | "cannot_run"): string => {
    // An account that can't run for a known reason says so, not just "can't run".
    const code = str(h, "code");
    const what =
      issue === "out" && resetsAt !== null
        ? i18n.t("providerHealth.chat.outUntil", { account, time: formatResetTime(resetsAt) })
        : issue === "cannot_run" && (code === "billing_past_due" || code === "subscription_unusable" || code === "claude_code_outdated" || code === "claude_code_managed" || code === "claude_code_no_answer" || code === "claude_code_did_not_ask")
          ? i18n.t(`providerHealth.chat.${code}`, { account })
          : i18n.t(`providerHealth.chat.${issue}`, { account });
    if (fallback) {
      const key = issue === "out" && resetsAt === null ? "providerHealth.chat.useUntilBack" : "providerHealth.chat.useMeanwhile";
      return i18n.t(key, { what, fallback });
    }
    return i18n.t(issue === "sign_in" ? "providerHealth.chat.noFallbackSignIn" : "providerHealth.chat.noFallback", { what });
  };
  switch (event) {
    case "out":
    case "sign_in":
    case "unreachable":
    case "cannot_run":
      return action(event);
    // Tamma keeps using the account: no fallback, just what to check.
    case "tools_hidden":
      return i18n.t("providerHealth.chat.tools_hidden", { account });
    case "hooks_off":
      return i18n.t("providerHealth.chat.hooks_off", { account });
    case "files_left_out": {
      if (Array.isArray(h["files"]) && h["files"].includes("*")) return i18n.t("providerHealth.chat.files_left_out_all");
      const files = Array.isArray(h["files"]) ? h["files"].filter((f): f is string => typeof f === "string").join(", ") : "";
      const more = typeof h["more"] === "number" ? h["more"] : 0;
      return i18n.t(more > 0 ? "providerHealth.chat.files_left_out_more" : "providerHealth.chat.files_left_out", { files, more: String(more) });
    }
    case "tools_back":
      return i18n.t("providerHealth.chat.toolsBack", { account });
    case "back":
      return i18n.t(h["switchedBack"] === true ? "providerHealth.chat.backSwitching" : "providerHealth.chat.back", { account });
    case "switched": {
      const to = healthAccount(h["to"]);
      if (!to) return null;
      return i18n.t(str(h, "reason") === "preemptive" ? "providerHealth.chat.movedNearly" : "providerHealth.chat.movedErrors", { from: account, to });
    }
    case "restrictions_skipped": {
      const to = healthAccount(h["to"]);
      if (!to) return null;
      const fromModel = str(h, "fromModel");
      const toModel = str(h, "toModel");
      const role = str(h, "role");
      const fromLabel = fromModel ? `${account} (${fromModel})` : account;
      const toLabel = toModel ? `${to} (${toModel})` : to;
      return role
        ? i18n.t("providerHealth.chat.restrictionsSkippedRole", { from: fromLabel, to: toLabel, role })
        : i18n.t("providerHealth.chat.restrictionsSkipped", { from: fromLabel, to: toLabel });
    }
    default:
      return null;
  }
}

/** Formats a command argv array (e.g. `["npm","run","test"]`) into a plain command string. */
export function formatCommandArgv(v: unknown): string | null {
  if (!Array.isArray(v)) return null;
  const parts = v
    .filter((x): x is string => typeof x === "string" && x.length > 0)
    .map((arg) => (/\s/.test(arg) ? JSON.stringify(arg) : arg));
  return parts.length > 0 ? parts.join(" ") : null;
}

const FLOW_KIND_TITLES: Record<string, string> = {
  "adl.issue-to-pr": "Fix and merge",
  "adl.plan": "Research and plan",
  "adl.triage": "Triage an issue",
  "adl.spec": "Write the spec",
  "adl.repo-hygiene": "Repository check",
  "tamma-ai.issue-to-pr": "issue-to-pr",
  "tamma-ai.bugfix-fast": "bugfix-fast",
  "tamma-ai.parallel-feature": "parallel-feature",
};

/** Maps a closed workflow definition id to a plain label. */
export function plainFlowKind(kind: string | null): string | null {
  if (!kind) return null;
  return plainFlowTitle(FLOW_KIND_TITLES[kind] ?? null);
}

/** Formats a local `orc_start_proposal` IPC payload into lines for the start proposal card. */
export function formatStartProposalDetails(raw: unknown): string[] {
  if (typeof raw !== "object" || raw === null) return [];
  const p = raw as Payload;
  const flowLabel = plainFlowKind(str(p, "flow_kind")) ?? plainFlowTitle(str(p, "flow_title"));
  return [flowLabel, str(p, "title"), str(p, "brief")].filter((v): v is string => v !== null);
}

/** A command's arguments as typed text (see `commandText`), or null when it isn't one. */
function argvText(v: unknown): string | null {
  if (!Array.isArray(v) || v.length === 0 || !v.every((x) => typeof x === "string")) return null;
  return commandText(v as string[]);
}

/** The test and lint commands a start proposal shows, as the person would type them. */
export function startProposalCommands(raw: unknown): { test: string | null; lint: string | null } {
  if (typeof raw !== "object" || raw === null) return { test: null, lint: null };
  const p = raw as Payload;
  return { test: argvText(p["test_command"]), lint: argvText(p["lint_command"]) };
}

/** Normalizes legacy persisted titles/summaries so replayed events also read plainly. */
export function plainFlowTitle(title: string | null): string | null {
  const playbook = title === "issue-to-pr" ? "tammaAi.issueToPr"
    : title === "bugfix-fast" ? "tammaAi.bugfix" : title === "parallel-feature" ? "tammaAi.parallel" : null;
  if (playbook) return i18n.t("tammaAi.planLabel", { playbook: i18n.t(playbook) });
  if (!title) return null;
  return title === "Issue to merged PR" ? "Fix and merge" : title;
}

export function plainStageTitle(title: string | null): string | null {
  if (!title) return null;
  return title === "Assess ambiguity" ? "Clarity check" : plainFlowTitle(title);
}

const WORKFLOW_STAGE_META: Record<string, { title: string; agent: string }> = {
  brief: { title: "Work brief", agent: "architect" },
  research: { title: "Research", agent: "researcher" },
  ambiguity: { title: "Clarity check", agent: "product_owner" },
  plan: { title: "Plan", agent: "architect" },
  epic: { title: "Write the epic", agent: "product_owner" },
  stories: { title: "Write the stories", agent: "product_owner" },
  docs: { title: "Write the spec files", agent: "tamma" },
  ux_design: { title: "Design the interface", agent: "ux_designer" },
  test_spec: { title: "Plan tests", agent: "tester" },
  implement: { title: "Implement", agent: "developer" },
  visual_verify: { title: "Check app screens", agent: "tamma" },
  diff_review: { title: "Review changes", agent: "reviewer" },
  push: { title: "Push changes", agent: "forge" },
  pr: { title: "Open pull request", agent: "forge" },
  merge: { title: "Merge", agent: "forge" },
  triage: { title: "Triage", agent: "product_owner" },
};

/**
 * Maps older raw routing role names on sub-thread events to their canonical role (D15-1,
 * mirrors `tamma_core::roles::legacy_roles`). `lead` stays as it is: the dock reads it as the
 * run's lead agent (`isLeadSubThread`).
 */
function canonicalSubAgentRole(raw: string): string {
  const lower = raw.trim().toLowerCase();
  if (lower.startsWith("reviewer-")) return "reviewer";
  switch (lower) {
    case "orc":
    case "chat":
      return "orchestrator";
    case "implementer":
    case "repairer":
    case "debugger":
    case "coder":
    case "senior_developer":
      return "developer";
    case "planner":
      return "architect";
    case "analyst":
    case "triager":
      return "product_owner";
    case "tech-writer":
    case "writer":
      return "tech_writer";
    case "ux-designer":
      return "ux_designer";
    case "security":
      return "pentester";
    case "qa":
    case "qa-lead":
      return "tester";
    default:
      return raw;
  }
}

function workflowStageMeta(stageId: string): { title: string; agent: string } {
  const base = stageId.replace(/-r\d+$/, "");
  return WORKFLOW_STAGE_META[stageId] ?? WORKFLOW_STAGE_META[base] ?? { title: plainStageTitle(stageId) ?? stageId, agent: "agent" };
}

function parseFailure(raw: unknown): { code: string; message: string; details: unknown } | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const fields = raw as Payload;
  const message = str(fields, "message");
  if (!message) return undefined;
  return { code: str(fields, "code") ?? "", message, details: fields["details"] };
}

function upsertWorkflowStageSubThread(
  state: DaemonState,
  opts: {
    workflowId: string;
    projectId: string;
    stageId: string;
    status: SubThreadStatus;
    agent?: string;
    failure?: { code: string; message: string; details: unknown };
  },
): void {
  const id = `${opts.workflowId}:${opts.stageId}`;
  const meta = workflowStageMeta(opts.stageId);
  const resolvedAgent = opts.agent ? canonicalSubAgentRole(opts.agent) : meta.agent;
  const existing = state.subThreads.find((s) => s.id === id);
  if (existing) {
    existing.status = opts.status;
    existing.workflowId = opts.workflowId;
    existing.workflowStage = true;
    if (opts.agent) existing.agent = resolvedAgent;
    if (!existing.title) existing.title = meta.title;
    if (opts.failure) existing.failure = opts.failure;
    else if (opts.status !== "error") delete existing.failure;
    return;
  }
  ensureProject(state, opts.projectId);
  state.subThreads.push({
    id,
    projectId: opts.projectId,
    agent: resolvedAgent,
    workflowId: opts.workflowId,
    workflowStage: true,
    title: meta.title,
    status: opts.status,
    ...(opts.failure ? { failure: opts.failure } : {}),
    lines: [],
  });
}

/**
 * A limits wait as it stands now: the waited-on accounts' live limits (after a re-check or a
 * Try again) win over the time the wait event carried. Disabled or removed accounts drop.
 */
export function limitsWaitNow(
  w: { accounts: string[]; accountIds?: string[]; resumesAt: number | null; canAutoCheck?: boolean },
  accounts: { id: string; checkEnabled?: boolean; status: string; limit?: { resetsAt: number | null; canAutoCheck?: boolean } | null }[],
): { accounts: string[]; accountIds?: string[]; resumesAt: number | null; canAutoCheck?: boolean } {
  const live = (w.accountIds ?? [])
    .map((id) => accounts.find((a) => a.id === id && a.checkEnabled !== false && a.status !== "removed")?.limit)
    .filter((l): l is { resetsAt: number | null; canAutoCheck?: boolean } => l != null);
  if (!live.length) return w;
  const times = live.map((l) => l.resetsAt).filter((t): t is number => t !== null);
  return {
    ...w,
    resumesAt: times.length ? Math.min(...times) : null,
    canAutoCheck: live.some((l) => l.canAutoCheck !== false || l.resetsAt !== null),
  };
}

const ACCOUNT_PREFIX_SEPARATORS = new Set(["-", "_", " ", ":", "/", "("]);

/**
 * Formats a provider + account display name without repeating the provider
 * prefix when `account` already equals `provider` (case-insensitive) or starts
 * with `provider` followed by a separator (`-`, `_`, ` `, `:`, `/`, `(`).
 */
export function formatAccountDisplayName(
  provider: string | null | undefined,
  account: string | null | undefined,
): string {
  const p = provider?.trim() ?? "";
  const a = account?.trim() ?? "";
  if (!p) return a;
  if (!a) return p;
  const pLower = p.toLowerCase();
  const aLower = a.toLowerCase();
  if (aLower === pLower) return a;
  if (aLower.startsWith(pLower)) {
    const nextChar = aLower[pLower.length];
    if (nextChar !== undefined && ACCOUNT_PREFIX_SEPARATORS.has(nextChar)) {
      return a;
    }
  }
  return `${p} ${a}`;
}

/** How a held heavy step leaves the load gate: each ends the wait the run shows. */
const MACHINE_GATE_ENDS = new Set(["released", "waited_out", "failed", "cancelled", "closed"]);

/** The limits a held heavy step waits on, as the gate names them. */
export const MACHINE_LIMITS = [
  "cpu",
  "memory",
  "disk",
  "heavy_steps",
  "heavy_steps.test_run",
  "heavy_steps.build",
  "heavy_steps.mutation_run",
  "heavy_steps.browser",
] as const;

/** One limit the load gate holds a step on, in words; a limit this build does not know is "other work". */
export function machineLimitText(limit: string): string {
  const key = `machine.limit.${limit}`;
  return i18n.t((key in en ? key : "machine.limit.other") as MessageKey);
}

/** "Waiting: this computer is busy (memory, builds)", for a step the load gate holds. */
export function machineWaitText(w: { limits: string[] }): string {
  const limits = [...new Set(w.limits.map(machineLimitText))].join(i18n.t("machine.limitSeparator"));
  return i18n.t("machine.waiting", { limits });
}

/** "Waiting for GLM Work — resumes at Tue 23:39" (local time). */
export function limitsWaitText(w: { accounts: string[]; resumesAt: number | null; canAutoCheck?: boolean }): string {
  const account = w.accounts.length ? w.accounts.join(", ") : i18n.t("limits.anAccount");
  if (w.resumesAt !== null) return i18n.t("limits.runWaiting", { account, time: formatResetTime(w.resumesAt) });
  // Nothing can tell Tamma when it is back: say so, and point at Try again.
  if (w.canAutoCheck === false) return i18n.t("limits.cantTellNamed", { account });
  return i18n.t("limits.runWaitingUnknown", { account });
}

/** A coding (or debug) run's step in words; `null` for a step the catalog does not know. */
export function codingStepLabel(kind: string, step: string | null): string | null {
  const key = `devruns.stage.${kind === "debug" ? "debug" : "coding"}.${step ?? ""}`;
  return key in en ? i18n.t(key as MessageKey) : null;
}

/** The run chip of a run that waits only on its own coding run: "coding · writing failing tests". */
export function codingWaitText(wait: { kind: string; step: string | null }): string {
  const debug = wait.kind === "debug";
  const step = codingStepLabel(wait.kind, wait.step);
  if (step) return i18n.t(debug ? "devruns.work.debug" : "devruns.work.coding", { step });
  return i18n.t(debug ? "devruns.work.debugPlain" : "devruns.work.codingPlain");
}

/** The pending tool approvals a run's turns (its stages', its coding and debug runs') wait on you for. */
export function runApprovalCount(
  run: Pick<WorkflowRunState, "workflowId" | "projectId">,
  approvals: readonly { projectId: string; subThreadId: string | null }[],
): number {
  return approvals.filter((a) => a.projectId === run.projectId && (a.subThreadId ?? "").startsWith(`${run.workflowId}:`)).length;
}

/**
 * A run's state chip: a pending tool approval or an escalation waits on you, whatever else it
 * does; a run waiting only on its own coding run is coding; otherwise its status.
 */
export function runChipText(run: WorkflowRunState, approvals: number): string {
  if (approvals > 0 && (run.status === "running" || run.status === "waiting")) {
    return approvals === 1 ? i18n.t("devruns.work.approvalOne") : i18n.t("devruns.work.approvals", { count: approvals });
  }
  if (run.status === "waiting" && run.codingWait) return codingWaitText(run.codingWait);
  if (run.status === "waiting" && run.codingStalled) {
    if (run.codingStalled.updateRequired) return i18n.t("devruns.work.updateRequired");
    return i18n.t(run.codingStalled.kind === "debug" ? "devruns.work.debugStalled" : "devruns.work.codingStalled");
  }
  if (run.status === "waiting" && run.waitingForLimits) return formatStatusLabel("waiting_for_limits");
  if (run.status === "running" && run.waitingForMachine) return machineWaitText(run.waitingForMachine);
  return formatStatusLabel(run.status);
}

/** Ends the run's hold at the load gate. The project's line goes with it only while it still
 *  says that hold (a run with a step gets its step back on the next sync). */
function endMachineWait(state: DaemonState, run: WorkflowRunState): void {
  const was = run.waitingForMachine;
  if (!was) return;
  delete run.waitingForMachine;
  const proj = ensureProject(state, run.projectId);
  if (was.shown !== undefined && proj.currentTask === was.shown) proj.currentTask = "";
}

/** Forgets what the run's coding run was doing (the run went on, or ended). */
function clearCodingRun(run: WorkflowRunState): void {
  delete run.codingWait;
  delete run.codingAsks;
  delete run.codingStalled;
  delete run.heldForOrchestrator;
}

/**
 * A waiting run's stage sub-thread waits on you only while something is asked of you: a run
 * that waits only on its own coding run (busy on its own) works. Tool approvals are not in the
 * stored events: the store adds them from the live turns (`subThreadWaitsOnApproval`).
 */
function waitingStageStatus(run: WorkflowRunState): SubThreadStatus {
  return run.status === "waiting" && (run.codingWait !== undefined || run.heldForOrchestrator === true) ? "running" : "waiting";
}

/**
 * Whether a live tool approval makes sub-thread `sub` wait on you: one of its own turn, or, for
 * its run's current stage, one of any turn of that run. A coding or debug run's turns run under
 * `{workflow}:coding` / `{workflow}:debug`, which no sub-thread has, so they count for the stage
 * that waits on them (as `runApprovalCount` counts them for the run).
 */
export function subThreadWaitsOnApproval(
  sub: Pick<SubThreadMeta, "id" | "projectId" | "status" | "workflowId">,
  runs: Readonly<Record<string, WorkflowRunState>>,
  approvals: readonly { projectId: string; subThreadId: string | null }[],
): boolean {
  if (approvals.some((a) => a.subThreadId === sub.id && a.projectId === sub.projectId)) return true;
  if (sub.status === "done" || sub.status === "error" || !sub.workflowId) return false;
  const run = runs[sub.workflowId];
  if (!run || run.projectId !== sub.projectId || !run.currentStageId) return false;
  if (sub.id !== `${run.workflowId}:${run.currentStageId}`) return false;
  return (run.status === "running" || run.status === "waiting") && runApprovalCount(run, approvals) > 0;
}

/** Whether sub-thread `id` is the current stage of a run busy on its own coding run. */
function busyCodingStage(state: DaemonState, id: string, workflowId: string | null): boolean {
  const run = workflowId ? state.workflowRuns[workflowId] : undefined;
  return !!run && run.currentStageId !== null && id === `${run.workflowId}:${run.currentStageId}` && waitingStageStatus(run) === "running";
}

/** Says the coding run's state on its stage's sub-thread: asking you, or busy on its own. */
function syncCodingStageSubThread(state: DaemonState, run: WorkflowRunState): void {
  if (run.status !== "waiting" || !run.currentStageId) return;
  if (!run.codingWait && !run.codingAsks && !run.codingStalled) return;
  const id = `${run.workflowId}:${run.currentStageId}`;
  const sub = state.subThreads.find((s) => s.id === id);
  if (sub && sub.status !== "done" && sub.status !== "error") sub.status = waitingStageStatus(run);
}

/**
 * The `workflow.status` lines about the run's coding run: busy (not waiting for you), stalled,
 * or waiting for you on a question or tool approvals. Nothing when it has no active coding run.
 */
export function codingStatusLines(status: { waiting_on?: unknown; coding?: unknown }): string[] {
  const c = status.coding && typeof status.coding === "object" ? (status.coding as Payload) : null;
  if (!c) return [];
  const debug = c["kind"] === "debug";
  const lines: string[] = [];
  const approvals = typeof c["pending_approvals"] === "number" ? c["pending_approvals"] : 0;
  if (c["waiting_for_person"] === true) lines.push(i18n.t(debug ? "devruns.workView.question.debug" : "devruns.workView.question.coding"));
  if (approvals === 1) lines.push(i18n.t("devruns.workView.approvalOne"));
  else if (approvals > 1) lines.push(i18n.t("devruns.workView.approvals", { count: approvals }));
  if (!lines.length && c["stalled"] === true) {
    lines.push(i18n.t(c["stalled_reason"] === "update_required" ? "tammaAi.guide.updateRequiredWaiting" : "devruns.workView.stalled"));
  }
  if (!lines.length && status.waiting_on === "coding") {
    const step = codingStepLabel(str(c, "kind") ?? "coding", str(c, "step")) ?? i18n.t(debug ? "devruns.work.debugPlain" : "devruns.work.codingPlain");
    lines.push(i18n.t(debug ? "devruns.workView.debug" : "devruns.workView.coding", { step }));
  }
  return lines;
}

/** Settles any active `run.update_required_waiting` note for `runId` once the run moves on or cancels. */
function settleUpdateWaitingNotice(state: DaemonState, projectId: string | null, runId: string | null, cancelled: boolean): void {
  if (!projectId || !runId) return;
  const rows = state.threads[projectId];
  if (!rows) return;
  let changed = false;
  const next = rows.map((row) => {
    if (row.kind !== "message" || row.updateWaitingRunId !== runId) return row;
    changed = true;
    const copy = { ...row };
    delete copy.updateRequired;
    delete copy.updateWaitingRunId;
    if (cancelled) copy.text = i18n.t("tammaAi.guide.updateRequiredCancelled");
    return copy;
  });
  if (changed) state.threads[projectId] = next;
}

/**
 * The work run a coding (or debug) run works for follows it: its step while it works, waiting on
 * you while it asks you something, and nothing of it once the coding run ends.
 */
function followCodingRun(state: DaemonState, ev: StoredEvent, p: Payload): void {
  const type = ev.type;
  const workId = str(p, "workId");
  const run = workId ? state.workflowRuns[workId] : undefined;
  if (!run) return;
  // The child can start its first turn before the parent publishes WORKFLOW.RUN.WAITING.
  // Neither step changes nor a debug hand-off move the coding attempt's start.
  const kind = str(p, "kind") ?? "coding";
  if ((type === "DEVRUN.RUN.STARTED" || type === "DEVRUN.RUN.RETRIED") && (kind === "coding" || kind === "debug")) {
    const attempts = run.delegatedAttempts ??= {};
    attempts[kind] = { runId: str(p, "runId"), startedAt: at(ev) };
    if (kind === "coding") delete attempts.debug;
  }
  if (run.status !== "waiting") return;
  // Only a run that waits on its coding run follows it.
  if (!run.codingWait && !run.codingAsks && !run.codingStalled) return;
  const current = { kind, step: str(p, "stage") };
  const root = !str(p, "parentRunId");
  switch (type) {
    case "DEVRUN.RUN.WAITING":
      // A coding run waiting on its own debug hand-off still works, and a question held for
      // the Orchestrator is not yours yet; anything else asks you (that hand-off too, once
      // debugging ended without a cause and Tamma gave you the question).
      if (str(p, "heldFor") === "orchestrator") {
        break;
      } else if (str(p, "reasonCode") === "needs_debug" && str(p, "waitingFor") !== "human") {
        if (!run.codingAsks) run.codingWait = current;
        delete run.codingStalled;
      } else {
        run.codingAsks = current;
        delete run.codingWait;
        delete run.codingStalled;
      }
      break;
    case "DEVRUN.RUN.STALLED":
      // A call failed and nothing runs it: stopped until the run is resumed, or waiting for an app update.
      run.codingStalled = str(p, "reasonCode") === "update_required" ? { ...current, updateRequired: true } : current;
      delete run.codingWait;
      delete run.codingAsks;
      break;
    case "DEVRUN.HANDOFF.STARTED":
      // The coding run's own note that its debug hand-off started; the hand-off's events
      // (which come first) say what runs.
      break;
    case "DEVRUN.RUN.COMPLETED":
    case "DEVRUN.RUN.ESCALATED":
    case "DEVRUN.RUN.HALTED":
    case "DEVRUN.RUN.CANCELLED":
      // A debug hand-off's end hands back to its coding run (whose answer follows). Its own
      // question goes with it (a cancelled hand-off gets no answer): the coding run works on.
      if (root) clearCodingRun(run);
      else if (run.codingAsks?.kind === current.kind) {
        delete run.codingAsks;
        run.codingWait = { kind: "coding", step: null };
      }
      break;
    default:
      // Started, stepped, answered or run again by the person: working on its own again.
      run.codingWait = current;
      delete run.codingAsks;
      delete run.codingStalled;
  }
  syncCodingStageSubThread(state, run);
  syncProjectWorkflowStatus(state, run.projectId);
}

function syncProjectWorkflowStatus(state: DaemonState, projectId: string): void {
  const proj = ensureProject(state, projectId);
  const subs = state.subThreads.filter((s) => s.projectId === projectId);
  const activeSubs = subs.filter((s) => s.status !== "done");
  proj.activeSubThreads = activeSubs.length;

  // A status check (`status-answer`) reads how the work stands; it is not work.
  const runs = Object.values(state.workflowRuns).filter((r) => r.projectId === projectId && !isStatusAnswerRun(r));
  // A run that waits only on its own coding run is busy, not waiting on you (its stage's
  // sub-thread says "running" for the same reason).
  const coding = (r: WorkflowRunState): boolean => r.status === "waiting" && (r.codingWait !== undefined || r.heldForOrchestrator === true);
  const waitingRun = runs.find((r) => (r.status === "waiting" && !coding(r)) || r.status === "escalated");
  const runningRun = runs.find((r) => r.status === "running" || coding(r));
  const waitingSub = activeSubs.some((s) => s.status === "waiting");

  if (proj.pendingQuestion || waitingRun || proj.pendingDecisions > 0 || waitingSub) {
    proj.status = "waiting_decision";
  } else if (runningRun || activeSubs.some((s) => s.status === "running")) {
    proj.status = "running";
  } else {
    proj.status = "idle";
  }

  const activeRun = waitingRun ?? runningRun;
  if (activeRun?.status === "running" && activeRun.waitingForMachine) {
    // Held at the load gate: said whether or not the run has named its step yet, and kept so
    // the hold's end clears it in the language it was shown in.
    proj.currentTask = machineWaitText(activeRun.waitingForMachine);
    activeRun.waitingForMachine.shown = proj.currentTask;
  } else if (activeRun?.currentStageId) {
    const stageTitle = workflowStageMeta(activeRun.currentStageId).title;
    proj.currentTask = activeRun.status === "escalated"
      ? `Needs you · ${stageTitle}`
      : activeRun.status === "waiting" && activeRun.waitingForLimits
        ? limitsWaitText(activeRun.waitingForLimits)
        : stageTitle;
  } else if (!activeRun && runs.length > 0 && activeSubs.length === 0) {
    proj.currentTask = "";
  }
}

/** A card and a chat question can outlast each other. Recheck the project when its card count changes. */
export function syncProjectDecisions(state: DaemonState, projectId: string): void {
  const project = state.projects.find((p) => p.id === projectId);
  if (!project) return;
  const count = state.decisions.filter((d) => d.projectId === projectId && d.status === "pending").length;
  if (project.pendingDecisions === count) return;
  project.pendingDecisions = count;
  syncProjectWorkflowStatus(state, projectId);
}

const RUN_ORIGINS: readonly RunOrigin[] = ["schedule", "project_added", "project_opened", "agent", "orchestrator", "direct"];

/** A run event's `origin`, when it is one Tamma sends. */
function runOrigin(v: unknown): RunOrigin | undefined {
  return RUN_ORIGINS.find((o) => o === v);
}

function ensureWorkflowRun(
  state: DaemonState,
  ev: StoredEvent,
  p: Payload,
  fallbackStatus: WorkflowRunStatus,
): WorkflowRunState | null {
  const workflowId = str(p, "workflow_id") ?? tag(ev, "workflowId");
  if (!workflowId) return null;
  const existing = state.workflowRuns[workflowId];
  const projectId =
    str(p, "project_id") ??
    str(p, "projectId") ??
    tag(ev, "projectId") ??
    existing?.projectId ??
    state.subThreads.find((s) => s.workflowId === workflowId)?.projectId;
  if (!projectId) return null;
  ensureProject(state, projectId);
  const definitionId = str(p, "definition_id") ?? existing?.definitionId ?? null;
  const source: "local" | "tamma_ai" =
    p["source"] === "tamma_ai" || definitionId?.startsWith("tamma-ai.") || existing?.source === "tamma_ai"
      ? "tamma_ai"
      : "local";
  const origin = runOrigin(p["origin"]) ?? existing?.origin;
  if (existing) {
    existing.updatedAt = at(ev);
    existing.definitionId = definitionId;
    existing.issueId = str(p, "issue_id") ?? existing.issueId;
    existing.source = source;
    if (origin) existing.origin = origin;
    return existing;
  }
  const created: WorkflowRunState = {
    workflowId,
    projectId,
    definitionId,
    issueId: str(p, "issue_id"),
    source,
    ...(origin ? { origin } : {}),
    status: fallbackStatus,
    currentStageId: null,
    stages: {},
    updatedAt: at(ev),
  };
  state.workflowRuns[workflowId] = created;
  return created;
}

export function plainDecisionSummary(
  summary: string,
  context?: {
    documentBody?: Record<string, unknown> | null;
    notDoneChecks?: readonly string[];
    unconfinedCheck?: boolean;
  } | null,
): string {
  if (context?.unconfinedCheck) {
    return i18n.t("decision.unconfinedCheck.summary");
  }
  const text = context?.notDoneChecks ? plainNotDoneSummary(summary, context.notDoneChecks) : summary;
  const rewritten = text.replace(/^Review the review and decide/i, "Check the reviewer's verdict and decide");
  const verdict =
    typeof context?.documentBody?.["verdict"] === "string"
      ? context.documentBody["verdict"].trim().toLowerCase()
      : "";
  if (
    verdict === "request_changes" &&
    /^Check the reviewer's verdict and decide whether work should continue\.?$/i.test(rewritten.trim())
  ) {
    return i18n.t("decision.reviewRequestChangesSummary");
  }
  return rewritten;
}

const ORDINAL_ROUND: Record<string, number> = {
  first: 1,
  second: 2,
  third: 3,
  fourth: 4,
  fifth: 5,
};

const PLAIN_DOC_SUBJECTS: Record<string, string> = {
  plan: "plan",
  review: "change",
  testspec: "test plan",
  "test spec": "test plan",
  testplan: "test plan",
  "test plan": "test plan",
  findings: "research",
  ambiguityassessment: "clarity check",
  "ambiguity assessment": "clarity check",
  triagedecision: "triage",
  "triage decision": "triage",
  acceptancecriteria: "acceptance criteria",
  "acceptance criteria": "acceptance criteria",
  backlogordering: "backlog order",
  "backlog ordering": "backlog order",
  sprintplan: "sprint plan",
  "sprint plan": "sprint plan",
  threatmodel: "threat model",
  "threat model": "threat model",
  uxspec: "UX spec",
  "ux spec": "UX spec",
};

function formatReviewCardTitle(subject: string, n: number): string {
  const num = Math.max(1, Math.trunc(n));
  if (subject === "plan") return i18n.t("decision.title.planReview", { n: num });
  return i18n.t("decision.title.changeReview", { n: num });
}

function formatDocumentAcceptanceTitle(subject: string, version: number): string {
  const v = Math.max(1, Math.trunc(version));
  if (subject === "plan") {
    return v <= 1 ? i18n.t("decision.title.acceptPlan") : i18n.t("decision.title.acceptUpdatedPlan", { n: v });
  }
  return v <= 1
    ? i18n.t("decision.title.acceptDocument", { subject })
    : i18n.t("decision.title.acceptUpdatedDocument", { subject, n: v });
}

/**
 * Normalizes verbose or legacy acceptance card titles:
 * - Review cards: `"Accept the second review (revision 2)"` → `"Review 3 of the change"`.
 * - Plan / other documents: `"Accept the plan"` stays unchanged; `"Accept the plan (revision 2)"`
 *   → `"Accept the updated plan (version 2)"`.
 */
export function plainDecisionTitle(
  title: string,
  context?: {
    documentType?: string | null;
    documentBody?: Record<string, unknown> | null;
    notDone?: boolean;
    notDoneChecks?: readonly string[];
    unconfinedCheck?: boolean;
  } | null,
): string {
  if (context?.unconfinedCheck) {
    return i18n.t("decision.unconfinedCheck.title");
  }
  const trimmed = title.trim();
  if (!trimmed) return title;
  if (context?.notDoneChecks || context?.notDone) return plainNotDoneTitle(trimmed, context.notDoneChecks);
  const escalation = escalationTitle(trimmed);
  if (escalation !== trimmed) return escalation;

  const clarifyIssue = /^Clarify\s+issue\s+(.+)$/i.exec(trimmed);
  if (clarifyIssue && isOpaqueId(clarifyIssue[1]!)) {
    return i18n.t("decision.title.clarifyRequirements");
  }

  const alreadyReview = /^Review\s+(\d+)\s+of\s+the\s+(change|plan)$/i.exec(trimmed);
  if (alreadyReview) {
    return formatReviewCardTitle(alreadyReview[2]!.toLowerCase(), Number(alreadyReview[1]));
  }

  const alreadyUpdated = /^Accept\s+the\s+updated\s+(.+?)\s*\(version\s+(\d+)\)$/i.exec(trimmed);
  if (alreadyUpdated) {
    const rawSubject = alreadyUpdated[1]!.trim().toLowerCase();
    return formatDocumentAcceptanceTitle(PLAIN_DOC_SUBJECTS[rawSubject] ?? rawSubject, Number(alreadyUpdated[2]));
  }

  const shortPlan = /^Accept\s+Plan\s+r(\d+)$/i.exec(trimmed);
  if (shortPlan) {
    return formatDocumentAcceptanceTitle("plan", Number(shortPlan[1]));
  }

  const legacy =
    /^Accept\s+the\s+(?:(first|second|third|fourth|fifth|round\s+(\d+))\s+)?(.+?)(?:\s*\((?:revision|version)\s+(\d+)\))?$/i.exec(
      trimmed,
    );
  if (!legacy) return title;

  const qualifierRaw = legacy[1]?.toLowerCase() ?? "";
  const round = legacy[2] ? Number(legacy[2]) : (ORDINAL_ROUND[qualifierRaw] ?? 1);
  const rev = legacy[4] ? Number(legacy[4]) : 1;
  const n = Math.max(1, round + rev - 1);
  const rawName = legacy[3]!.trim().toLowerCase();

  if (rawName === "review") {
    const bodySubject = context?.documentBody?.["subject"];
    const bodySubjectKind =
      bodySubject && typeof bodySubject === "object" && !Array.isArray(bodySubject)
        ? String((bodySubject as Record<string, unknown>)["kind"] ?? "").toLowerCase()
        : "";
    const subject =
      bodySubjectKind === "document" && context?.documentType?.toLowerCase() === "plan" ? "plan" : "change";
    return formatReviewCardTitle(subject, n);
  }

  const subject = PLAIN_DOC_SUBJECTS[rawName] ?? rawName;
  return formatDocumentAcceptanceTitle(subject, n);
}

function stringMap(v: unknown): Record<string, string> | null {
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const out: Record<string, string> = {};
  for (const [k, val] of Object.entries(v as Record<string, unknown>)) {
    if (typeof val === "string" && k.trim() && val.trim()) out[k.trim()] = val.trim();
  }
  return Object.keys(out).length > 0 ? out : null;
}

function at(ev: StoredEvent): number {
  const t = Date.parse(ev.recorded_at);
  return Number.isNaN(t) ? Date.now() : t;
}

export function ensureProject(state: DaemonState, id: string, name?: string | null): Project {
  let p = state.projects.find((x) => x.id === id);
  if (!p) {
    state.projects.push({
      id,
      name: name ?? id,
      scratch: false,
      branch: null,
      pr: null,
      status: "idle",
      currentTask: "",
      activeSubThreads: 0,
      pendingDecisions: 0,
      completed: false,
    });
    if (state.activeProjectId === null) state.activeProjectId = id;
    p = state.projects[state.projects.length - 1]!;
  }
  return p;
}

/**
 * The run moved on (it resumed, started again or ended), so its last completion card stops
 * waiting on the person. The card may be filed under another project than the run's, and a
 * snapshot keeps the record and the thread row as separate copies: close both.
 */
function markCompletionClosed(state: DaemonState, workflowId: string): void {
  const record = state.completions[workflowId];
  if (record) record.closed = true;
  for (const thread of Object.values(state.threads)) {
    const row = thread.find((item) => item.id === `completion-${workflowId}`);
    if (row?.kind === "completion") row.closed = true;
  }
}

export function pushThread(state: DaemonState, projectId: string, item: OrcItem): void {
  ensureProject(state, projectId);
  if (!state.threads[projectId]) state.threads[projectId] = [];
  const thread = state.threads[projectId];
  const i = thread.findIndex((x) => x.id === item.id);
  if (i >= 0) thread[i] = item;
  else placeNewRow(thread, item);
}

function parseAskOptions(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim().slice(0, 256);
    if (!trimmed || out.includes(trimmed)) continue;
    out.push(trimmed);
    if (out.length >= 6) break;
  }
  return out;
}

function parseAskQuestions(raw: unknown): AskQuestionItem[] {
  if (!Array.isArray(raw)) return [];
  const out: AskQuestionItem[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "object" || item === null) continue;
    const q = item as Payload;
    const text = typeof q["text"] === "string" ? q["text"].trim().slice(0, 2000) : "";
    if (!text) continue;
    const rawId = typeof q["id"] === "string" ? q["id"].trim().slice(0, 64) : "";
    let id = rawId && !seen.has(rawId) ? rawId : "";
    if (!id) {
      let n = out.length + 1;
      while (seen.has(`q${n}`)) n++;
      id = `q${n}`;
    }
    seen.add(id);
    out.push({ id, text, options: parseAskOptions(q["options"]) });
    if (out.length >= 8) break;
  }
  return out;
}

/**
 * Pairs a user's reply with the latest open unanswered `asks: true` question card in the
 * project thread so both the question and the answer display on that same card.
 */
export function attachOpenAskAnswer(
  state: DaemonState,
  projectId: string,
  messageId: string,
  text: string,
  answeredAt: number,
  knownAskId?: string | null,
): string | null {
  const thread = state.threads[projectId];
  if (!thread) return null;
  if (knownAskId) {
    const idx = thread.findIndex(
      (row) => row.kind === "message" && row.role === "orc" && row.asks && row.id === knownAskId,
    );
    if (idx >= 0) {
      const ask = thread[idx];
      if (ask && ask.kind === "message") {
        thread[idx] = { ...ask, answeredText: text, answeredAt };
        return ask.id;
      }
    }
  }
  for (let i = thread.length - 1; i >= 0; i--) {
    const row = thread[i];
    if (!row || row.id === messageId) continue;
    if (row.kind !== "message") continue;
    if (row.role === "orc" && row.asks) {
      if (row.answeredText) return null;
      thread[i] = { ...row, answeredText: text, answeredAt };
      return row.id;
    }
    // Skip non-ask orchestrator messages (e.g. a trailing note after `chat.ask`) so the user's
    // reply still attaches to the open question card; stop once we reach an earlier user turn.
    // One written before the question does not end it either.
    if (row.role === "user" && !row.beforeQuestion) return null;
  }
  return null;
}

/** Rolls back an optimistic answer attachment when sending fails. */
export function detachOpenAskAnswer(state: DaemonState, projectId: string, askId: string): void {
  const thread = state.threads[projectId];
  if (!thread) return;
  const idx = thread.findIndex(
    (row) => row.kind === "message" && row.role === "orc" && row.asks && row.id === askId,
  );
  if (idx >= 0) {
    const ask = thread[idx];
    if (ask && ask.kind === "message") {
      thread[idx] = { ...ask, answeredText: null, answeredAt: null };
    }
  }
}

/**
 * Posts `item` at the end of the project's timeline, removing an earlier row with its id: a
 * row updated by a later event (the start card going from "Approve and start" to "Tamma started
 * work") is news, so it sits below the latest message, ordered by its latest event.
 */
export function repostThread(state: DaemonState, projectId: string, item: OrcItem): void {
  const thread = state.threads[projectId];
  if (thread) {
    const i = thread.findIndex((x) => x.id === item.id);
    if (i >= 0) thread.splice(i, 1);
  }
  pushThread(state, projectId, item);
}

function meter(v: unknown): UsageMeter | null {
  if (typeof v !== "object" || v === null) return null;
  const m = v as Payload;
  const pct = num(m, "pct");
  return {
    pct: pct === null ? null : Math.max(0, Math.min(100, Math.round(pct))),
    resetsAt: num(m, "resetsAt"),
    observedAt: num(m, "observedAt"),
  };
}

const ACCOUNT_STATUSES: readonly AccountStatus[] = ["active", "standby", "exhausted", "cooldown"];

function upsertAccount(state: DaemonState, p: Payload): ProviderAccount | null {
  const id = str(p, "accountId");
  if (!id) return null;
  let a = state.accounts.find((x) => x.id === id);
  if (!a) {
    state.accounts.push({
      id,
      provider: str(p, "provider") ?? id,
      account: str(p, "account") ?? "",
      plan: str(p, "plan") ?? "",
      status: "standby",
      live: { pct: null, resetsAt: null, observedAt: null },
      passive: { pct: null, resetsAt: null, observedAt: null },
      planCap: null,
      models: [],
    });
    a = state.accounts[state.accounts.length - 1]!;
  }
  a.provider = str(p, "provider") ?? a.provider;
  if ("vendor" in p && "billing" in p) {
    const company = p["billing"] === "subscription" && str(p, "vendor");
    if (company) a.subscriptionCompany = company;
    else delete a.subscriptionCompany;
  }
  a.account = str(p, "account") ?? a.account;
  a.plan = str(p, "plan") ?? a.plan;
  if ("limits" in p) a.limit = normalizeLimit(p["limits"]);
  a.status = oneOf(p["status"], ACCOUNT_STATUSES) ?? a.status;
  a.live = meter(p["live"]) ?? a.live;
  a.passive = meter(p["passive"]) ?? a.passive;
  if (Array.isArray(p["models"])) a.models = strList(p["models"]);
  const cap = p["planCap"];
  if (typeof cap === "object" && cap !== null) {
    const c = cap as Payload;
    const used = num(c, "used");
    const max = num(c, "cap");
    if (used !== null && max !== null && max > 0) a.planCap = { used, cap: max, unit: str(c, "unit") ?? "requests" };
  }
  return a;
}

/** The quota pill mirrors the active account (honest "unknown" when none). */
export function syncQuotaPill(state: DaemonState): void {
  const a = state.accounts.find((x) => x.status === "active");
  if (!a) {
    // No active account (e.g. the only one is exhausted): the earlier healthy
    // reading no longer describes anything the agent can use.
    state.quota = { provider: "—", account: "—", sessionPct: null, weeklyPct: null, level: "unknown" };
    return;
  }
  const pct = a.live.pct ?? a.passive.pct;
  state.quota = {
    provider: a.provider,
    account: a.account,
    sessionPct: pct,
    weeklyPct: a.passive.pct,
    level: pct === null ? "unknown" : pct >= 95 ? "critical" : pct >= 90 ? "warn" : "ok",
  };
}

function setStatus(state: DaemonState, id: string, status: AccountStatus): void {
  const a = state.accounts.find((x) => x.id === id);
  if (a) a.status = status;
}

/** Events recorded for one switch land within this of each other. */
const SAME_SWITCH_MS = 60_000;

/** The newest recorded switch that `match` accepts. */
function latestFailover(state: DaemonState, match: (f: FailoverEntry) => boolean): FailoverEntry | undefined {
  for (let i = state.failover.length - 1; i >= 0; i -= 1) {
    const f = state.failover[i]!;
    if (match(f)) return f;
  }
  return undefined;
}

/** The id of the work an event names, from its payload or its tag. */
function eventWorkflow(ev: StoredEvent): string | undefined {
  return (ev.payload ? str(ev.payload, "workflowId") : null) ?? tag(ev, "workflowId") ?? undefined;
}

/**
 * Records one account switch. `quota` marks the two records of one quota switch
 * (`PROVIDER_FAILOVER.QUOTA.FELL_BACK` and `PROVIDER.QUOTA.EXHAUSTED` with `to`, in either
 * order): the second joins the first, so one switch is one entry, and keeps the more
 * specific reason (an accepted offer or a nearly-used-up move over "ran out").
 */
function failover(state: DaemonState, ev: StoredEvent, from: string, to: string, reason: FailoverReason, task: string, quota = false): void {
  if (state.failover.some((f) => f.id === ev.event_id)) return;
  const when = at(ev);
  const workflowId = eventWorkflow(ev);
  if (quota) {
    // Only the latest switch of the same work (both naming none counts as the same).
    const last = latestFailover(state, (f) => f.workflowId === workflowId);
    if (last && last.from === from && last.to === to && Math.abs(last.at - when) <= SAME_SWITCH_MS) {
      if (last.reason === "exhausted" && reason !== "exhausted") last.reason = reason;
      if (!last.task && task) last.task = task;
      return;
    }
  }
  state.failover.push({ id: ev.event_id, at: when, from, to, reason, task, ...(workflowId ? { workflowId } : {}) });
  if (state.failover.length > 200) state.failover.splice(0, state.failover.length - 200);
}

function decision(state: DaemonState, id: string): LawhDecision | undefined {
  return state.decisions.find((d) => d.id === id);
}

export function decisionOptions(v: unknown): DecisionOption[] {
  if (!Array.isArray(v)) return [];
  return v.flatMap((o): DecisionOption[] => {
    if (typeof o !== "object" || o === null) return [];
    const p = o as Payload;
    const id = str(p, "id");
    const label = str(p, "label");
    if (!id || !label) return [];
    const detail = str(p, "detail");
    return [{ id, label, votes: num(p, "votes") ?? 0, recommended: bool(p, "recommended") ?? false, ...(detail ? { detail } : {}) }];
  });
}

/** Structural guard for configs arriving from the daemon. */
export function asStudioConfig(v: unknown): StudioConfig | null {
  if (typeof v !== "object" || v === null) return null;
  const c = v as Partial<StudioConfig>;
  if (typeof c.autonomy !== "number" || typeof c.switching !== "object" || typeof c.review !== "object") return null;
  if (typeof c.tasks !== "object" || typeof c.roles !== "object" || c.tasks === null || c.roles === null) return null;
  const rawTasks = c.tasks as Record<string, unknown>;
  const fallbackTask = (k: (typeof TASK_KINDS)[number]): string[] => {
    const direct = strList(rawTasks[k]);
    if (direct.length > 0) return direct;
    if (k === "research" || k === "clarity" || k === "chat") {
      const plan = strList(rawTasks["planning"]);
      if (plan.length > 0) return plan;
    }
    if (k === "debug") {
      const code = strList(rawTasks["coding"]);
      if (code.length > 0) return code;
    }
    return [...DEFAULT_CONFIG.tasks[k]];
  };
  const merged: StudioConfig = {
    ...DEFAULT_CONFIG,
    ...c,
    switching: { ...DEFAULT_CONFIG.switching, ...c.switching },
    review: { ...DEFAULT_CONFIG.review, ...c.review },
    tasks: Object.fromEntries(TASK_KINDS.map((k) => [k, fallbackTask(k)])) as StudioConfig["tasks"],
    roles: Object.fromEntries(
      ROLES.map((r) => {
        const role = (c.roles as Record<string, unknown>)[r] as Payload | undefined;
        return [r, { allow: strList(role?.["allow"]), deny: strList(role?.["deny"]) }];
      }),
    ) as StudioConfig["roles"],
  };
  return validateConfig(merged).length === 0 ? merged : null;
}

const SUB_STATUSES: readonly SubThreadStatus[] = ["running", "waiting", "error", "done"];
const TASK_STATUSES: readonly TaskStatus[] = ["backlog", "todo", "in_progress", "in_review", "done"];
const PRIORITIES: readonly TaskPriority[] = ["urgent", "high", "medium", "low", "none"];
const SENDER_KINDS: readonly SenderKind[] = ["user", "agent", "system"];

function tag(ev: StoredEvent, key: string): string | null {
  const hit = ev.tags?.find((t) => t.key === key);
  return hit && typeof hit.value === "string" && hit.value.length > 0 ? hit.value : null;
}

export function projectStoredEvent(state: DaemonState, ev: StoredEvent, effects: Effect[]): void {
  const p: Payload = ev.payload && typeof ev.payload === "object" ? ev.payload : {};
  switch (ev.type) {
    case "DOCUMENT.REVIEW.RECORDED":
    case "DOCUMENT.PRODUCE.RECORDED": {
      const workflowId = str(p, "workflow_id");
      if (!workflowId) return;
      const projectId = str(p,"projectId") ?? state.subThreads.find(s => s.workflowId === workflowId)?.projectId;
      if (!projectId) return;
      const reviewKind = ev.type === "DOCUMENT.REVIEW.RECORDED" || p["document_type"] === "plan" ? "plan" : p["document_type"] === "review" ? "diff" : null;
      if (!reviewKind) return;
      const id = `review-${workflowId}-${reviewKind}`;
      const previous = state.threads[projectId]?.find(item => item.id === id);
      if (!previous && p["document_type"] === "plan") return;
      pushThread(state, projectId, {kind:"review", id, workflowId, reviewKind, version:ev.event_id, at:previous?.at ?? at(ev)});
      return;
    }
    case "PROJECT.REGISTRATION.REMOVED": {
      const id = str(p,"projectId");
      state.projects = state.projects.filter(project => project.id !== id);
      if (state.activeProjectId === id) state.activeProjectId = state.projects[0]?.id ?? null;
      return;
    }
    case "PROJECT.REGISTRATION.RECORDED": {
      const id = str(p, "projectId");
      if (!id) return;
      const proj = ensureProject(state, id, str(p, "name"));
      if (p["registered"] === true) proj.registered = true;
      proj.name = str(p, "name") ?? proj.name;
      const repoPath = str(p, "repoPath") ?? str(p, "repo_path") ?? str(p, "path");
      if (repoPath) proj.repoPath = repoPath;
      proj.branch = str(p, "branch") ?? proj.branch;
      const git = bool(p, "git");
      if (git !== null) proj.git = git;
      proj.currentTask = str(p, "currentTask") ?? proj.currentTask;
      proj.scratch = bool(p, "scratch") ?? proj.scratch;
      return;
    }
    case "PROJECT.JEV_REASONING.CHANGED": {
      // The switch in Settings → Projects reads the value again from the daemon.
      const id = str(p, "projectId");
      if (id) state.jevReasoningRevision[id] = (state.jevReasoningRevision[id] ?? 0) + 1;
      return;
    }
    case "REPO.HYGIENE.RECORDED": {
      const id = str(p, "projectId");
      if (id) recordRepoHygiene(state, id, p);
      return;
    }
    case "REPO.COMMIT_PUSH.RECORDED": {
      const id = str(p, "projectId");
      if (id) recordCommitPush(state, id, p);
      return;
    }
    case "PROJECT.COMPLETION.FLAGGED": {
      // Desktop sends both; the daemon's projects table is keyed by `project_id`.
      const id = str(p, "projectId") ?? str(p, "project_id");
      const completed = bool(p, "completed");
      if (!id || completed === null) return;
      ensureProject(state, id).completed = completed;
      return;
    }
    case "ORC.TOOL.COMPLETED":
    case "ORC.TOOL.APPROVAL_REQUIRED":
    case "ORC.TOOL.DENIED":
    case "ORC.TOOL.FAILED": {
      const projectId = str(p, "projectId");
      if (!projectId) return;
      const proposalId = str(p, "proposalId");
      const pending = ev.type === "ORC.TOOL.APPROVAL_REQUIRED";
      // A dry run plans and lands nothing: it is never "started work", and leaves cards alone.
      const dryRun = ev.type === "ORC.TOOL.COMPLETED" && p["tool"] === "workflow.start" && p["dryRun"] === true;
      // A start that ran without a card replaces any card still waiting in that project.
      const startRan = ev.type === "ORC.TOOL.COMPLETED" && p["tool"] === "workflow.start" && !proposalId && !dryRun;
      // What Tamma starts or proposes by itself after a failure leaves a waiting card as it is.
      if (((pending && proposalId) || startRan) && p["keepsCards"] !== true && state.threads[projectId]) {
        for (const existing of state.threads[projectId]) {
          if (existing.kind === "activity" && existing.proposalId && existing.proposalId !== proposalId) {
            existing.proposalId = null;
            existing.label = i18n.t("chat.start.superseded");
          }
        }
      }
      // Events carry ids and closed codes only (never paths, commands, or free text);
      // OrcRow fetches proposal details through the local-only `orc_start_proposal` IPC.
      const flowLabel = plainFlowKind(str(p, "flowKind")) ?? plainFlowTitle(str(p, "flowTitle"));
      // A start refused for its argument shape, or for a missing project folder, says what it
      // means by its closed code; every other failure keeps the general card.
      // A start refused because the thread's requirements run is still open is no settings block.
      const startCard = ev.type === "ORC.TOOL.FAILED" && p["tool"] === "workflow.start"
        ? START_FAILURES.get(String(p["code"]))
        : ev.type === "ORC.TOOL.DENIED" ? START_REFUSALS.get(String(p["code"])) : undefined;
      if (startCard) {
        pushThread(state, projectId, {
          kind: "activity", id: ev.event_id, at: at(ev), label: i18n.t(startCard.label), projectId,
          proposalId: null, details: [i18n.t(startCard.detail)], runId: null,
        });
        return;
      }
      const details = flowLabel ? [flowLabel] : [];
      const labels: Record<string, string> = {
        // A held built-in tool call has no start proposal: it waits for the person's OK.
        "ORC.TOOL.APPROVAL_REQUIRED": proposalId
          ? i18n.t("chat.start.ready")
          // A yes in chat can't remove it: Tamma says what is unsaved and where to remove it.
          : p["tool"] === "worktree.remove" ? i18n.t("chat.tool.copyStays") : i18n.t("chat.tool.needsOk"),
        "ORC.TOOL.DENIED": "Action blocked by your settings",
        "ORC.TOOL.FAILED": "Tamma could not complete the action",
      };
      const label = dryRun
        ? i18n.t("chat.start.dryRun")
        : labels[ev.type] ?? TOOL_ACTIVITY[String(p["tool"])] ?? "Tamma completed an action";
      // The start card is (re)posted below the latest message each time it changes.
      repostThread(state, projectId, {
        kind: "activity", id: proposalId ?? ev.event_id, at: at(ev), label, projectId,
        proposalId: pending ? proposalId : null, details, runId: str(p, "workflowId"),
      });
      // A start waiting on you is a decision: the Decisions pane lists it too.
      if (pending && proposalId) effects.push({ type: "attention", tab: "lawh" });
      return;
    }
    case "ORC.START.DISMISSED": {
      // You turned the start down: it no longer waits, here or under Decisions.
      const projectId = str(p, "projectId");
      const proposalId = str(p, "proposalId");
      const row = projectId && proposalId
        ? state.threads[projectId]?.find((x) => x.kind === "activity" && x.id === proposalId)
        : undefined;
      if (row?.kind === "activity" && projectId) {
        repostThread(state, projectId, { ...row, at: at(ev), proposalId: null, label: i18n.t("chat.start.dismissed") });
      }
      return;
    }
    case "ORC.WORK.NOT_STARTED": {
      // Tamma meant to start work, and nothing started or waits on you: say so plainly.
      const projectId = str(p, "projectId");
      if (!projectId) return;
      const detail = NOT_STARTED_DETAILS.get(String(p["code"]));
      pushThread(state, projectId, {
        kind: "activity", id: ev.event_id, at: at(ev), label: i18n.t("chat.notStarted.label"), projectId,
        proposalId: null, details: detail ? [i18n.t(detail)] : [], runId: null,
      });
      return;
    }
    case "ORC.BUILTIN_TOOL.COMPLETED": {
      // Tamma's own calls already show as ORC.TOOL.* activity; this records agents' and yours.
      const projectId = str(p, "projectId");
      const did = BUILTIN_ACTIVITY[String(p["tool"])];
      const caller = str(p, "caller");
      if (!projectId || !did || caller === "tamma") return;
      pushThread(state, projectId, {
        kind: "activity", id: ev.event_id, at: at(ev), label: `${caller === "person" ? "You" : "An agent"} ${did}`,
        projectId, proposalId: null, details: [], runId: null,
      });
      return;
    }
    case "ORC.TRIGGER.RECEIVED":
    case "ORC.TRIGGER.INTERRUPTED": {
      const projectId = str(p, "projectId");
      if (!projectId) return;
      const received = ev.type === "ORC.TRIGGER.RECEIVED";
      const label = received
        ? (WAKE_REASON[String(p["kind"])] ?? "Tamma woke up")
        : "A wake-up was interrupted by a restart and was not repeated";
      const details = received ? [str(p, "label")].filter((v): v is string => v !== null) : [];
      if (received && p["late"] === true) details.push("Ran late: Tamma was offline at the scheduled time");
      pushThread(state, projectId, {
        kind: "activity", id: ev.event_id, at: at(ev), label, projectId, proposalId: null, details, runId: null,
      });
      return;
    }
    case "REQUIREMENTS.RUN.STARTED":
    case "REQUIREMENTS.RUN.STEPPED":
    case "REQUIREMENTS.RUN.WAITING":
    case "REQUIREMENTS.RUN.ANSWERED":
    case "REQUIREMENTS.RUN.COMPLETED":
    case "REQUIREMENTS.RUN.ESCALATED":
    case "REQUIREMENTS.RUN.HALTED":
    case "REQUIREMENTS.RUN.CANCELLED":
    case "REQUIREMENTS.RUN.STALLED":
    case "REQUIREMENTS.ROUTE.ASKED":
    case "REQUIREMENTS.ROUTE.RESOLVED": {
      // Events carry ids, stages and counts only: the run itself is read from tammad.
      const projectId = str(p, "projectId") ?? tag(ev, "projectId");
      if (projectId) effects.push({ type: "requirements.refresh", projectId });
      if (ev.type === "REQUIREMENTS.RUN.CANCELLED") {
        settleUpdateWaitingNotice(state, projectId, str(p, "runId") ?? tag(ev, "runId"), true);
      } else if (
        ev.type === "REQUIREMENTS.RUN.STEPPED" ||
        ev.type === "REQUIREMENTS.RUN.WAITING" ||
        ev.type === "REQUIREMENTS.RUN.ANSWERED" ||
        ev.type === "REQUIREMENTS.RUN.COMPLETED" ||
        ev.type === "REQUIREMENTS.RUN.ESCALATED" ||
        ev.type === "REQUIREMENTS.RUN.HALTED"
      ) {
        settleUpdateWaitingNotice(state, projectId, str(p, "runId") ?? tag(ev, "runId"), false);
      }
      return;
    }
    case "DEVRUN.RUN.STARTED":
    case "DEVRUN.RUN.STEPPED":
    case "DEVRUN.RUN.WAITING":
    case "DEVRUN.RUN.ANSWERED":
    case "DEVRUN.RUN.COMPLETED":
    case "DEVRUN.RUN.ESCALATED":
    case "DEVRUN.RUN.HALTED":
    case "DEVRUN.RUN.CANCELLED":
    case "DEVRUN.RUN.STALLED":
    case "DEVRUN.RUN.RETRIED":
    case "DEVRUN.HANDOFF.STARTED": {
      // Debug and coding runs: events carry ids, stages and counts only; the run is read from tammad.
      const projectId = str(p, "projectId") ?? tag(ev, "projectId");
      if (projectId) effects.push({ type: "devruns.refresh", projectId });
      if (ev.type === "DEVRUN.RUN.CANCELLED") {
        settleUpdateWaitingNotice(state, projectId, str(p, "runId") ?? tag(ev, "runId"), true);
      } else if (
        ev.type === "DEVRUN.RUN.STEPPED" ||
        ev.type === "DEVRUN.RUN.WAITING" ||
        ev.type === "DEVRUN.RUN.ANSWERED" ||
        ev.type === "DEVRUN.RUN.RETRIED" ||
        ev.type === "DEVRUN.RUN.COMPLETED" ||
        ev.type === "DEVRUN.RUN.ESCALATED" ||
        ev.type === "DEVRUN.RUN.HALTED"
      ) {
        settleUpdateWaitingNotice(state, projectId, str(p, "runId") ?? tag(ev, "runId"), false);
      }
      followCodingRun(state, ev, p);
      return;
    }
    case "ORC.QUEUE.CHANGED": {
      // Ids and state only: the queue itself is read from tammad.
      const projectId = str(p, "projectId") ?? tag(ev, "projectId");
      if (projectId) effects.push({ type: "chatQueue.refresh", projectId });
      return;
    }
    case "ORC.MESSAGE.SUBMITTED":
    case "ORC.MESSAGE.APPENDED": {
      const projectId = p["projectId"];
      if (typeof projectId !== "string") return;
      const orc = ev.type === "ORC.MESSAGE.APPENDED";
      const id = (!orc && str(p, "commandId")) || ev.event_id;
      const timestamp = at(ev);
      const submittedText = str(p, "text");
      // Mirror open_questions in crates/tamma-cli/src/chat.rs. Each project keeps its
      // latest chat.ask until a later submission, even when either event omits text.
      // One written before Tamma's latest question is no answer to it: the question stays open.
      const beforeQuestion = p["beforeQuestion"] === true;
      if (ev.type === "ORC.MESSAGE.SUBMITTED" && !beforeQuestion) {
        const project = state.projects.find((proj) => proj.id === projectId);
        if (project?.pendingQuestion) {
          delete project.pendingQuestion;
          syncProjectWorkflowStatus(state, projectId);
        }
      } else if (p["asks"] === true) {
        ensureProject(state, projectId).pendingQuestion = { id, text: submittedText ?? "", at: timestamp };
        syncProjectWorkflowStatus(state, projectId);
      }
      // A message to a thread gathering requirements may omit its text in events; when present
      // render the typed text, otherwise preserve any local echo for the same commandId before
      // falling back to the placeholder.
      const answered = ev.type === "ORC.MESSAGE.SUBMITTED" && str(p, "requirementsRunId") !== null;
      const existing = state.threads[projectId]?.find((row) => row.id === id);
      const existingText = existing?.kind === "message" && existing.text.trim() ? existing.text : null;
      const existingAttachments = existing?.kind === "message" ? existing.attachments : orc ? undefined : state.sentFiles[id];
      const parsedAttachments: MessageAttachment[] | undefined = !orc && Array.isArray(p["attachments"])
        ? p["attachments"].flatMap((raw, idx): MessageAttachment[] => {
            if (!raw || typeof raw !== "object") return [];
            const r = raw as Payload;
            const name = str(r, "name");
            if (!name) return [];
            const attId = str(r, "id") ?? `${id}-att-${idx + 1}`;
            const sizeBytes = typeof r["sizeBytes"] === "number" && Number.isFinite(r["sizeBytes"]) ? Math.max(0, r["sizeBytes"]) : 0;
            const lineCount = typeof r["lineCount"] === "number" && Number.isFinite(r["lineCount"]) ? Math.max(0, r["lineCount"]) : 0;
            const preview = str(r, "preview");
            const localMatch = existingAttachments?.[idx]?.name === name ? existingAttachments[idx] : existingAttachments?.find((a) => a.name === name);
            return [{
              id: attId,
              name,
              sizeBytes,
              lineCount,
              ...(preview !== null ? { preview } : {}),
              ...(localMatch?.content ? { content: localMatch.content } : {}),
            }];
          })
        : undefined;
      const attachments = parsedAttachments && parsedAttachments.length > 0 ? parsedAttachments : (!orc ? existingAttachments : undefined);
      const hasAttachments = Boolean(attachments && attachments.length > 0);
      const text = submittedText?.trim()
        ? submittedText
        : answered
          ? (existingText ?? i18n.t("requirements.thread.sentAnswer"))
          : hasAttachments
            ? ""
            : null;
      if (answered) effects.push({ type: "requirements.refresh", projectId });
      if (text === null && !hasAttachments) return;
      // A provider notice from the Orchestrator reads in the person's language.
      const health = orc ? providerHealthText(p["providerHealth"]) : null;
      // So do the messages that no flow can run: none was downloaded yet, or Tamma is too old.
      const notice = p["kind"];
      const flows = orc && (notice === "flows.missing" || notice === "flows.unusable") ? i18n.t(notice) : null;
      // And why a request waits for Tamma's prompts (they are coming, the computer seems
      // offline, the prompt store is not answering, only an update or free disk space helps), or
      // why one that waited for its flow ended without a run.
      const prompts =
        orc &&
        (notice === "prompts.downloading" ||
          notice === "prompts.offline" ||
          notice === "prompts.failing" ||
          notice === "prompts.update_needed" ||
          notice === "prompts.cannot_save" ||
          notice === "flows.held_unavailable" ||
          notice === "flows.held_off" ||
          notice === "flows.held_turned_off" ||
          notice === "flows.held_too_deep" ||
          notice === "flows.held_invalid" ||
          notice === "flows.held_recent" ||
          notice === "flows.held_expired" ||
          notice === "flows.held_not_allowed" ||
          notice === "flows.held_asker_unknown" ||
          notice === "flows.held_failed")
          ? i18n.t(notice)
          : null;
      const updateNotice =
        orc && notice === "run.update_required"
          ? i18n.t("tammaAi.guide.updateRequired")
          : orc && notice === "run.update_required_waiting"
            ? i18n.t("tammaAi.guide.updateRequiredWaiting")
            : null;
      const updateRequired =
        orc && (notice === "run.update_required" || notice === "run.update_required_waiting" || notice === "flows.unusable");
      const updateWaitingRunId = orc && notice === "run.update_required_waiting" ? str(p, "runId") : null;
      const asks = orc && p["asks"] === true;
      const askOptions = asks ? parseAskOptions(p["options"]) : [];
      const askQuestions = asks ? parseAskQuestions(p["questions"]) : [];
      const existingMsg = existing?.kind === "message" ? existing : null;
      const replyToAskId = !orc && !beforeQuestion
        ? attachOpenAskAnswer(state, projectId, id, text ?? "", timestamp, existingMsg?.replyToAskId)
        : null;
      // A Tamma AI run paused on a question: the thread answers it under this note.
      const brainRunId = orc && str(p, "kind") === "tamma_ai.waiting" ? str(p, "runId") : null;
      pushThread(state, projectId, {
        kind: "message",
        id,
        failure: str(p, "failure"),
        ...(orc && p["quota"] ? { quota: parseQuotaOffer(p["quota"]) } : {}),
        ...(orc && parseProviderStatus(p["quota"]).length > 0 ? { accounts: parseProviderStatus(p["quota"]) } : {}),
        ...(orc && providerStatusHint(p["quota"]) ? { accountsHint: providerStatusHint(p["quota"]) } : {}),
        ...(asks
          ? {
              asks: true,
              ...(askOptions.length ? { askOptions } : {}),
              ...(askQuestions.length ? { askQuestions } : {}),
              ...(existingMsg?.answeredText
                ? { answeredText: existingMsg.answeredText, answeredAt: existingMsg.answeredAt ?? null }
                : {}),
            }
          : {}),
        ...(replyToAskId ? { replyToAskId } : {}),
        ...(beforeQuestion ? { beforeQuestion } : {}),
        ...(brainRunId ? { brainRunId } : {}),
        role: orc ? "orc" : "user",
        author: str(p, "author") ?? (orc ? "Tamma" : "you"),
        ...(orc && p["kind"] === "run.fixing" && !health ? { repairNotice: true } : {}),
        ...(updateRequired ? { updateRequired: true } : {}),
        ...(updateWaitingRunId ? { updateWaitingRunId } : {}),
        text: health ?? flows ?? prompts ?? updateNotice ?? text ?? "",
        ...(attachments && attachments.length > 0 ? { attachments } : {}),
        at: timestamp,
        streaming: false,
      });
      return;
    }
    case "ORC.PEER.APPROVAL_REQUIRED":
    case "ORC.PEER.QUEUED":
    case "ORC.PEER.SENT":
    case "ORC.PEER.RECEIVED":
    case "ORC.PEER.REPLIED":
    case "ORC.PEER.TIMED_OUT":
    case "ORC.PEER.REJECTED": {
      const messageId = str(p, "messageId") ?? tag(ev, "messageId");
      if (!messageId) return;
      const fromProjectId = str(p, "fromProjectId") ?? "";
      const toProjectId = str(p, "toProjectId") ?? "";
      const fromComputer = str(p, "fromComputer") ?? "This computer";
      const toComputer = str(p, "toComputer") ?? "This computer";
      const isInbound =
        ev.type === "ORC.PEER.RECEIVED" ||
        (ev.type === "ORC.PEER.REPLIED" && str(p, "direction") === "outbound");
      const projectId =
        str(p, "projectId") ??
        tag(ev, "projectId") ??
        (isInbound ? toProjectId : fromProjectId);
      if (!projectId) return;
      const direction: "inbound" | "outbound" = isInbound ? "inbound" : "outbound";
      const id = `peer-${direction}-${messageId}`;
      const existing = state.threads[projectId]?.find(
        (item): item is PeerMessageItem => item.kind === "peer_message" && item.id === id,
      );
      const status: PeerMessageStatus =
        ev.type === "ORC.PEER.APPROVAL_REQUIRED"
          ? "pending_approval"
          : ev.type === "ORC.PEER.QUEUED"
            ? "queued_offline"
            : ev.type === "ORC.PEER.SENT"
              ? str(p, "status") === "acked" || str(p, "ackedAt") !== null
                ? "acked"
                : "sent"
              : ev.type === "ORC.PEER.RECEIVED"
                ? "acked"
                : ev.type === "ORC.PEER.REPLIED"
                  ? "replied"
                  : ev.type === "ORC.PEER.TIMED_OUT"
                    ? "timed_out"
                    : "rejected";
      const keys = strList(p["metadataKeys"]);
      pushThread(state, projectId, {
        kind: "peer_message",
        id,
        messageId,
        direction,
        fromProjectId: fromProjectId || existing?.fromProjectId || projectId,
        fromComputer: fromComputer || existing?.fromComputer || "This computer",
        toProjectId: toProjectId || existing?.toProjectId || projectId,
        toComputer: toComputer || existing?.toComputer || "This computer",
        remote: bool(p, "remote") ?? existing?.remote ?? false,
        status,
        metadataKeys: keys.length > 0 ? keys : (existing?.metadataKeys ?? []),
        text: existing?.text ?? null,
        reply: existing?.reply ?? null,
        at: existing?.at ?? at(ev),
      });
      effects.push({ type: "peer.hydrate", projectId });
      return;
    }
    case "ORC.FOCUS.REQUESTED": {
      const projectId = str(p, "projectId");
      const taskId = str(p, "taskId");
      if (!projectId || !taskId) return;
      const title = state.tasks.find((t) => t.id === taskId)?.title;
      pushThread(state, projectId, {
        kind: "divider",
        id: ev.event_id,
        taskId,
        label: `Task · ${taskId}${title ? ` ${title}` : ""}`,
        at: at(ev),
      });
      ensureProject(state, projectId).currentTask = `${taskId}${title ? ` · ${title}` : ""}`;
      return;
    }
    case "SUBTHREAD.SPAWN.RECORDED":
    case "SUBTHREAD.STATUS.CHANGED": {
      const id = str(p, "subThreadId");
      if (!id) return;
      const status = oneOf(p["status"], SUB_STATUSES);
      const reason = p["failure"];
      const fields = reason && typeof reason === "object" ? reason as Payload : {};
      let message = str(fields, "message");
      if (message && str(p, "agent") === "Tamma AI") {
        const guidance = guidanceFor(str(fields, "code")?.replace(/^TAMMA_AI\./, "BRAIN."));
        message = i18n.t(guidance ? `tammaAi.guide.${guidance}` : "tammaAi.run.status.failed");
      }
      const failure = message ? { message, code: str(fields, "code") ?? "", details: fields["details"] } : undefined;
      const existing = state.subThreads.find((s) => s.id === id);
      const stageTitle = plainStageTitle(str(p, "title"));
      const parentThreadId = str(p, "parentThreadId") ?? str(p, "parent_thread_id");
      const isLead = bool(p, "isLead") ?? bool(p, "is_lead");
      const nextAgent = str(p, "executor") ?? str(p, "agent");
      if (existing) {
        // Older daemons say "waiting" for a stage whose run is busy on its own coding run:
        // nothing is asked of you, so it stays working. A status that says what it waits on
        // (`waitingOn`, e.g. a tool approval of that coding run) is taken as given.
        const said = str(p, "waitingOn") !== null;
        if (status) existing.status = status === "waiting" && !said && busyCodingStage(state, id, str(p, "workflowId") ?? existing.workflowId ?? null) ? "running" : status;
        if (nextAgent) existing.agent = canonicalSubAgentRole(nextAgent);
        const workflowId = str(p, "workflowId");
        if (workflowId) existing.workflowId = workflowId;
        if (parentThreadId) existing.parentThreadId = parentThreadId;
        if (isLead !== null) existing.isLead = isLead;
        if (failure) existing.failure = failure;
        else if (status && status !== "error") delete existing.failure;
        existing.title = stageTitle ?? existing.title;
        // A stage that starts or stops waiting on you (a tool approval) moves its project too.
        if (said) syncProjectWorkflowStatus(state, existing.projectId);
        return;
      }
      const projectId = str(p, "projectId");
      if (!projectId) return;
      ensureProject(state, projectId);
      state.subThreads.push({
        id,
        projectId,
        agent: canonicalSubAgentRole(nextAgent ?? "agent"),
        ...(failure ? { failure } : {}),
        ...(str(p,"workflowId") ? {workflowId: String(p["workflowId"])} : {}),
        ...(parentThreadId ? { parentThreadId } : {}),
        ...(isLead !== null ? { isLead } : {}),
        workflowStage: !!str(p, "workflowId") && !parentThreadId,
        title: stageTitle ?? "",
        status: status === "waiting" && str(p, "waitingOn") === null && busyCodingStage(state, id, str(p, "workflowId")) ? "running" : status ?? "running",
        lines: [],
      });
      return;
    }
    case "THREAD.ROLE.UPDATED": {
      const id = str(p, "threadId") ?? str(p, "subThreadId");
      const nextRole = str(p, "role") ?? str(p, "agent");
      if (!id || !nextRole) return;
      const existing = state.subThreads.find((s) => s.id === id);
      if (existing) existing.agent = canonicalSubAgentRole(nextRole);
      return;
    }
    case "SUBTHREAD.OUTPUT.APPENDED":
    case "SUBTHREAD.STEER.SUBMITTED":
    case "SUBTHREAD.STEER.REPLIED": {
      const id = str(p, "subThreadId");
      const text = str(p, "text");
      const sub = id ? state.subThreads.find((s) => s.id === id) : undefined;
      if (!sub || !text) return;
      const who = ev.type === "SUBTHREAD.STEER.SUBMITTED" ? "user" : ev.type === "SUBTHREAD.STEER.REPLIED" ? "agent" : (oneOf(p["who"], ["agent", "tool"] as const) ?? "agent");
      const lineId = ev.type === "SUBTHREAD.STEER.SUBMITTED" ? str(p, "steerEventId") ?? ev.event_id : ev.event_id;
      if (!sub.lines.some((l) => l.id === lineId)) sub.lines.push({ id: lineId, who, text, at: at(ev) });
      if (ev.type === "SUBTHREAD.STEER.SUBMITTED") {
        // Mirror into orc's thread without an orc turn unless @orc was named.
        // Not free: the sub-agent spends tokens and orc's context grows.
        const loud = bool(p, "mentionsOrc") ?? false;
        pushThread(state, sub.projectId, {
          kind: "intervention",
          id: `iv-${lineId}`,
          subThreadId: sub.id,
          agent: sub.agent,
          userText: text,
          agentReply: state.steerReceipts[lineId]?.reply ?? "",
          at: at(ev),
          silent: !loud,
          orcTokens: num(p, "orcTokens") ?? 0,
        });
      } else if (ev.type === "SUBTHREAD.STEER.REPLIED" || str(p, "messageId")) {
        const steerId = str(p, "steerEventId") ?? str(p, "messageId");
        const thread = state.threads[sub.projectId] ?? [];
        const card = thread.find((x) => x.kind === "intervention" && (steerId ? x.id === `iv-${steerId}` : x.subThreadId === sub.id && !x.agentReply));
        if (steerId) state.steerReceipts[steerId] = { reply: text };
        if (card && card.kind === "intervention") card.agentReply = text;
      }
      return;
    }
    case "THREAD.MESSAGE.QUEUED":
    case "THREAD.STEER.APPLIED": {
      const threadId = str(p, "threadId") ?? str(p, "thread_id") ?? tag(ev, "threadId");
      if (!threadId) return;
      const senderKind = oneOf(p["senderKind"] ?? p["sender_kind"], SENDER_KINDS) ?? "user";
      const senderThreadId = str(p, "senderThreadId") ?? str(p, "sender_thread_id");
      const senderAttemptId = str(p, "senderAttemptId") ?? str(p, "sender_attempt_id");
      const senderThreadTitle = str(p, "senderThreadTitle") ?? str(p, "sender_thread_title");
      const hop = num(p, "hop") ?? 0;
      const messageId =
        str(p, "messageId") ?? str(p, "message_id") ?? str(p, "steerId") ?? str(p, "steer_id") ?? ev.event_id;
      const text = str(p, "text") ?? str(p, "body");
      const projectId = str(p, "projectId") ?? str(p, "project_id") ?? tag(ev, "projectId");
      recordAgentMessageInbound(state, {
        threadId,
        projectId,
        messageId,
        text,
        senderKind,
        senderThreadId,
        senderAttemptId,
        senderThreadTitle,
        hop,
        at: at(ev),
      });
      return;
    }
    case "THREAD.NOTICE.RECORDED": {
      const projectId = str(p, "projectId") ?? str(p, "project_id") ?? tag(ev, "projectId");
      const threadId = str(p, "threadId") ?? str(p, "thread_id") ?? tag(ev, "threadId");
      const text = threadNoticeText(p);
      if (!text) return;
      const id = str(p, "messageId") ?? str(p, "message_id") ?? ev.event_id;
      const sub = threadId ? state.subThreads.find((s) => s.id === threadId) : undefined;
      if (sub) {
        if (!sub.lines.some((l) => l.id === id)) sub.lines.push({ id, who: "agent", text, at: at(ev) });
        return;
      }
      if (!projectId) return;
      pushThread(state, projectId, {
        kind: "message",
        id,
        role: "orc",
        author: "Tamma",
        text,
        at: at(ev),
        streaming: false,
      });
      return;
    }
    case "THREAD.AGENT_MESSAGE.SENT": {
      const fromThreadId = str(p, "fromThreadId") ?? str(p, "from_thread_id") ?? tag(ev, "threadId");
      const toThreadId = str(p, "toThreadId") ?? str(p, "to_thread_id") ?? tag(ev, "targetThreadId");
      if (!fromThreadId || !toThreadId) return;
      const messageId = str(p, "messageId") ?? str(p, "message_id") ?? ev.event_id;
      const mode = str(p, "mode") ?? "auto";
      const outcome = str(p, "outcome") ?? (mode === "steer" ? "steered" : "queued");
      recordAgentMessageSent(state, {
        fromThreadId,
        toThreadId,
        fromThreadTitle: str(p, "fromThreadTitle") ?? str(p, "senderThreadTitle"),
        toThreadTitle: str(p, "toThreadTitle") ?? str(p, "targetThreadTitle"),
        messageId,
        mode,
        outcome,
        at: at(ev),
        senderProjectId: str(p, "projectId") ?? tag(ev, "projectId"),
        targetProjectId: str(p, "targetProjectId") ?? tag(ev, "targetProjectId"),
      });
      return;
    }
    case "THREAD.AGENT_WAIT.STARTED": {
      const fromThreadId = str(p, "fromThreadId") ?? str(p, "threadId") ?? tag(ev, "threadId");
      const targetThreadId = str(p, "targetThreadId") ?? str(p, "toThreadId") ?? tag(ev, "targetThreadId");
      if (!fromThreadId || !targetThreadId) return;
      const id = str(p, "waitId") ?? str(p, "wait_id") ?? ev.event_id;
      recordAgentWaitStarted(state, {
        id,
        fromThreadId,
        targetThreadId,
        targetThreadTitle: str(p, "targetThreadTitle") ?? str(p, "toThreadTitle"),
        at: at(ev),
        senderProjectId: str(p, "projectId") ?? tag(ev, "projectId"),
      });
      return;
    }
    case "THREAD.AGENT_WAIT.FINISHED": {
      const fromThreadId = str(p, "fromThreadId") ?? str(p, "threadId") ?? tag(ev, "threadId");
      const targetThreadId = str(p, "targetThreadId") ?? str(p, "toThreadId") ?? tag(ev, "targetThreadId");
      if (!fromThreadId || !targetThreadId) return;
      const timedOut = bool(p, "timedOut") ?? bool(p, "timed_out") ?? false;
      recordAgentWaitFinished(state, {
        id: str(p, "waitId") ?? str(p, "wait_id"),
        fromThreadId,
        targetThreadId,
        targetThreadTitle: str(p, "targetThreadTitle") ?? str(p, "toThreadTitle"),
        timedOut,
        at: at(ev),
        senderProjectId: str(p, "projectId") ?? tag(ev, "projectId"),
      });
      return;
    }
    case "POLICY.AUTONOMY.CHANGED": {
      if (num(p, "policyGeneration") === null) return;
      const v = num(p, "value");
      if (v === null || !Number.isInteger(v) || v < 70 || v > 100) return;
      recordPolicyChange(
        state,
        { id: ev.event_id, at: at(ev), old: num(p, "previous") ?? state.autonomy, new: v, surface: str(p, "surface") ?? "desktop", actor: str(p, "changedBy") ?? str(p, "actor") ?? "you" },
        effects,
      );
      return;
    }
    case "PROVIDER.QUOTA.UPDATED": {
      if (upsertAccount(state, p)) syncQuotaPill(state);
      return;
    }
    case "PROVIDER.QUOTA.EXHAUSTED": {
      const id = str(p, "accountId");
      if (!id) return;
      upsertAccount(state, { ...p, status: "exhausted" });
      const to = str(p, "to");
      if (to && to !== id) {
        setStatus(state, to, "active");
        failover(state, ev, id, to, "exhausted", str(p, "task") ?? "", true);
      }
      syncQuotaPill(state);
      return;
    }
    case "PROVIDER.FAILOVER.SWITCHED": {
      const from = str(p, "from");
      const to = str(p, "to");
      if (!from || !to) return;
      setStatus(state, from, "standby");
      setStatus(state, to, "active");
      failover(state, ev, from, to, oneOf(p["kind"] ?? p["reason"], ["preemptive", "exhausted", "recovered", "manual", "error", "restrictions_unenforced"] as const) ?? "manual", str(p, "task") ?? "");
      syncQuotaPill(state);
      return;
    }
    case "PROVIDER_FAILOVER.QUOTA.FELL_BACK": {
      // Work moved off a used-up (or nearly used-up) account. A quota switch has no
      // `PROVIDER.FAILOVER.SWITCHED`, so this is its record in the recent switches. The person
      // hears about it from the Orchestrator in the chat, never as a banner.
      const from = str(p, "fromAccountId");
      const to = str(p, "toAccountId");
      if (!from || !to || from === to) return;
      const out = p["fromReason"] !== "nearly_used_up";
      if (out) setStatus(state, from, "exhausted");
      else if (state.accounts.find((a) => a.id === from)?.status === "active") setStatus(state, from, "standby");
      setStatus(state, to, "active");
      const reason: FailoverReason = p["mode"] === "accepted" ? "manual" : out ? "exhausted" : "preemptive";
      failover(state, ev, from, to, reason, str(p, "task") ?? "", true);
      syncQuotaPill(state);
      return;
    }
    case "PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED": {
      const from = str(p, "fromAccountId");
      const to = str(p, "toAccountId");
      if (!from || !to || from === to) return;
      failover(state, ev, from, to, "restrictions_unenforced", str(p, "role") ?? "", true);
      return;
    }
    case "CONTEXT_HANDOFF.PREPARE.SUCCEEDED": {
      // The task's context was handed to the account the work moved to: marks that switch.
      // Only the work's latest switch, and only a handoff of the work from the account it
      // left (`fromInstanceId`): a routine turn handed its own account's history, a handoff
      // of other work, or one older than the switch changes nothing.
      const target = str(p, "targetInstanceId") ?? tag(ev, "providerInstanceId");
      const source = str(p, "fromInstanceId");
      if (!target || !source || source === target) return;
      const workflowId = eventWorkflow(ev);
      if (!workflowId) return;
      const entry = latestFailover(state, (f) => f.workflowId === workflowId);
      if (!entry || entry.to !== target || entry.from !== source) return;
      const after = at(ev) - entry.at;
      if (after >= 0 && after <= SAME_SWITCH_MS) entry.carried = true;
      return;
    }
    case "PROVIDER.QUOTA.RECOVERED": {
      const id = str(p, "accountId");
      if (!id) return;
      const acct = upsertAccount(state, p);
      const from = str(p, "switchedFrom");
      if (from && acct) {
        // auto_return_on_recovery: the daemon switched back to the primary.
        setStatus(state, from, "standby");
        acct.status = "active";
        failover(state, ev, from, id, "recovered", str(p, "task") ?? "");
      } else if (acct && acct.status === "exhausted") {
        acct.status = "standby";
      }
      syncQuotaPill(state);
      return;
    }
    case "PROVIDER.LIMIT.NOTICE": {
      // Account state only. The person hears about it from the Orchestrator, as a chat
      // message (`ORC.MESSAGE.APPENDED` kind `provider.health`), never as a banner.
      const acct = upsertAccount(state, p);
      if (!acct) return;
      if (p["notice"] === "out") acct.status = "exhausted";
      else if (p["notice"] === "back" && acct.status === "exhausted") acct.status = "standby";
      syncQuotaPill(state);
      return;
    }
    case "LAWH.DECISION.PUBLISHED": {
      const id = str(p, "decisionId");
      const projectId = str(p, "projectId");
      const title = str(p, "title");
      if (!id || !projectId || !title) return;
      const existing = decision(state, id);
      const isTask = p["source"] === "task" || id.startsWith("task-");
      const taskKind = oneOf(p["taskKind"], ["acceptance", "clarification", "action", "escalation", "governance_change", "peer_message", "reviewer", "help", "test_command"] as const);
      const rev = num(p, "revision");
      const subject = p["subject"] && typeof p["subject"] === "object" && !Array.isArray(p["subject"]) ? (p["subject"] as Payload) : null;
      const subjectKind = subject ? str(subject, "kind") : null;
      const notDone = subjectKind === "not_done";
      const notDoneAcceptAsIs = notDone && subject?.["accept_as_is"] === true;
      const doc = p["document"] && typeof p["document"] === "object" && !Array.isArray(p["document"]) ? (p["document"] as Payload) : null;
      const docId =
        (doc ? str(doc, "id") : null) ??
        (subject ? str(subject, str(subject, "kind") === "document" ? "id" : "document_id") : null) ??
        existing?.documentId ??
        null;
      const docType = (doc ? str(doc, "type") : null) ?? existing?.documentType ?? null;
      const rawBody = doc?.["body"];
      const docBody =
        rawBody && typeof rawBody === "object" && !Array.isArray(rawBody)
          ? (rawBody as Record<string, unknown>)
          : (existing?.documentBody ?? null);
      const workflowId = str(p, "workflowId") ?? tag(ev, "workflowId") ?? existing?.workflowId;
      const stepTitles = stringMap(p["stepTitles"]) ?? existing?.stepTitles;
      const isComputerOnly = subject?.["computer_only"] === true || existing?.computerOnly === true;
      const isUnconfinedCheck = subject?.["unconfined_check"] === true || existing?.unconfinedCheck === true;
      const checks = notDone && subject ? { notDoneChecks: readFailedChecks(subject) } : {};
      const display = {
        documentType: docType,
        documentBody: docBody,
        ...(isUnconfinedCheck ? { unconfinedCheck: true } : {}),
        ...checks,
      };
      const normalizedTitle = plainDecisionTitle(title, display);
      const command = existing?.command ?? (subject ? str(subject, "command") : null) ?? undefined;
      const rawTruncated = subject ? num(subject, "command_truncated") : null;
      const commandTruncated = existing?.command
        ? existing.commandTruncated
        : rawTruncated && rawTruncated > 0
          ? rawTruncated
          : undefined;
      const d: LawhDecision = {
        id,
        projectId,
        title: normalizedTitle,
        summary: plainDecisionSummary(str(p, "summary") ?? "", display),
        ...checks,
        ...(command ? { command } : {}),
        ...(commandTruncated ? { commandTruncated } : {}),
        url: str(p, "url") ?? "",
        status: existing?.status ?? "pending",
        at: at(ev),
        severity: oneOf(p["severity"], ["normal", "always_escalate"] as const) ?? "normal",
        // A reviewer question saved by an earlier version may still offer "Add an account";
        // reviews never need a second account now, so that choice is dropped.
        options: decisionOptions(p["options"])
          .filter((o) => !(taskKind === "reviewer" && o.id === "add_account"))
          .filter(
            (o) =>
              !notDone ||
              o.id !== "accept" ||
              subject?.["needs_confirmation"] === true ||
              subject?.["confirm_completion"] === true ||
              subject?.["accept_as_is"] === true ||
              o.label === "Accept as is",
          ),
        myVote: existing?.myVote ?? null,
        lockedOption: existing?.lockedOption ?? null,
        source: isTask ? "task" : (existing?.source ?? "lawh"),
        ...(taskKind ? { taskKind } : existing?.taskKind ? { taskKind: existing.taskKind } : {}),
        ...(subjectKind ? { subjectKind } : existing?.subjectKind ? { subjectKind: existing.subjectKind } : {}),
        ...(notDone ? { notDone } : {}),
        ...(notDoneAcceptAsIs || existing?.notDoneAcceptAsIs ? { notDoneAcceptAsIs: true } : {}),
        ...(isComputerOnly ? { computerOnly: true } : {}),
        ...(isUnconfinedCheck ? { unconfinedCheck: true } : {}),
        ...(isTask ? { taskRevision: rev !== null && rev >= 1 ? Math.trunc(rev) : (existing?.taskRevision ?? 1) } : {}),
        ...(workflowId ? { workflowId } : {}),
        ...(docId ? { documentId: docId } : {}),
        ...(docType ? { documentType: docType } : {}),
        ...(docBody ? { documentBody: docBody } : {}),
        ...(stepTitles ? { stepTitles } : {}),
        ...(subject && str(subject, "kind") === "repo-hygiene" ? { repoHygiene: true } : existing?.repoHygiene ? { repoHygiene: true } : {}),
        ...(subject && str(subject, "kind") === "git-commit-push" ? { commitPush: true } : existing?.commitPush ? { commitPush: true } : {}),
        ...(subject && str(subject, "kind") === "git-commit-push" && str(subject, "id") === "hooks"
          ? { commitPushHooks: true }
          : existing?.commitPushHooks
            ? { commitPushHooks: true }
            : {}),
        ...(subject && str(subject, "kind") === "git-commit-push" && subject["commit"] === false
          ? { commitPushOnly: true }
          : existing?.commitPushOnly
            ? { commitPushOnly: true }
            : {}),
        ...(existing?.hookFiles ? { hookFiles: existing.hookFiles } : {}),
        ...(existing?.hookCommands ? { hookCommands: existing.hookCommands } : {}),
        ...(existing?.hookOpaque !== undefined ? { hookOpaque: existing.hookOpaque } : {}),
        ...(existing?.hookLevel !== undefined ? { hookLevel: existing.hookLevel } : {}),
        ...(p["escalated"] === true || taskKind === "escalation" || existing?.escalated ? { escalated: true } : {}),
        ...(taskKind === "escalation" ? { escalation: readEscalation(title, subject, p["reason"], existing?.escalation) } : {}),
        ...(taskKind === "clarification" && clarificationQuestions(subject).length
          ? { questions: clarificationQuestions(subject) }
          : existing?.questions
            ? { questions: existing.questions }
            : {}),
      };
      if (existing) Object.assign(existing, d);
      else state.decisions.push(d);
      pushThread(state, projectId, { kind: "decision", id: `dc-${id}`, decisionId: id, title: normalizedTitle, severity: d.severity, at: d.at });
      syncProjectDecisions(state, projectId);
      if (d.status === "pending") effects.push({ type: "attention", tab: "lawh" });
      return;
    }
    case "LAWH.DECISION.LOCKED": {
      const d = decision(state, str(p, "decisionId") ?? "");
      const optionId = str(p, "optionId");
      if (!d || !optionId || !d.options.some((o) => o.id === optionId)) return;
      d.lockedOption = optionId;
      d.status = "decided";
      syncProjectDecisions(state, d.projectId);
      return;
    }
    case "TASK.GATE.CANCELLED": {
      const d = decision(state, str(p, "task_id") ?? "");
      if (!d) return;
      d.lawhStatus = "withdrawn";
      d.status = "decided";
      syncProjectDecisions(state, d.projectId);
      return;
    }
    case "READING_ROOM.DECISION.REVISED": {
      const id = str(p, "decisionId");
      if (!id) return;
      const d = decision(state, id);
      const rev = num(p, "revision");
      const st = oneOf(p["status"], ["open", "answered", "stale", "withdrawn"] as const);
      if (d) {
        if (rev !== null && rev >= 1) d.revision = Math.trunc(rev);
        if (st) {
          d.lawhStatus = st;
          if (st === "withdrawn") d.status = "decided";
          else if (st === "open" || st === "stale") {
            d.status = "pending";
            d.lockedOption = null;
          }
          syncProjectDecisions(state, d.projectId);
        }
      }
      effects.push({ type: "lawh.refresh" });
      return;
    }
    case "READING_ROOM.ANSWER.RECORDED": {
      const id = str(p, "decisionId");
      if (!id) return;
      const d = decision(state, id);
      if (!d) {
        effects.push({ type: "lawh.refresh" });
        return;
      }
      const rev = num(p, "revision");
      const seq = num(p, "seq");
      const threshold = num(p, "threshold");
      if (rev !== null && rev >= 1) d.revision = Math.trunc(rev);
      if (seq !== null && seq >= 0) d.answerSeq = Math.trunc(seq);
      if (threshold !== null && threshold >= 1) d.quorum = Math.trunc(threshold);
      const votes = p["votes"];
      if (votes && typeof votes === "object" && !Array.isArray(votes)) {
        const tally = votes as Payload;
        for (const opt of d.options) {
          const count = num(tally, opt.id);
          opt.votes = count !== null && count >= 0 ? Math.trunc(count) : 0;
        }
      }
      return;
    }
    case "READING_ROOM.DECISION.SETTLED": {
      const id = str(p, "decisionId");
      const optionId = str(p, "optionId");
      if (!id || !optionId) return;
      const d = decision(state, id);
      if (!d) {
        effects.push({ type: "lawh.refresh" });
        return;
      }
      const rev = num(p, "revision");
      if (rev !== null && rev >= 1) d.revision = Math.trunc(rev);
      if (d.options.some((o) => o.id === optionId)) {
        d.lockedOption = optionId;
        d.status = "decided";
        d.lawhStatus = "answered";
        syncProjectDecisions(state, d.projectId);
      }
      return;
    }
    case "CONFIG.CHANGE.APPLIED": {
      if (num(p, "generation") === null || p["projectKey"] !== "global") return;
      const c = asStudioConfig(p["config"]);
      if (c) state.config = c;
      return;
    }
    case "CONFIG.PROPOSAL.PUBLISHED": {
      const id = str(p, "proposalId") ?? ev.event_id;
      const c = asStudioConfig(p["config"]);
      if (!c) return;
      const changes = Array.isArray(p["changes"])
        ? (p["changes"] as unknown[]).flatMap((x) => {
            if (typeof x !== "object" || x === null) return [];
            const ch = x as Payload;
            const path = str(ch, "path");
            return path ? [{ path, before: String(ch["before"] ?? ""), after: String(ch["after"] ?? "") }] : [];
          })
        : [];
      if (state.proposals.some((x) => x.id === id)) return;
      state.proposals.push({
        id,
        prompt: str(p, "prompt") ?? "",
        summary: str(p, "summary") ?? "Tamma proposed a settings change",
        changes,
        config: c,
        notUnderstood: strList(p["notUnderstood"]),
        status: "pending",
        at: at(ev),
      });
      return;
    }
    case "TASK.ISSUE.SYNCED": {
      const id = str(p, "taskId");
      const title = str(p, "title");
      if (!id || !title) return;
      const task: TaskItem = {
        id,
        title,
        status: oneOf(p["status"], TASK_STATUSES) ?? "todo",
        priority: oneOf(p["priority"], PRIORITIES) ?? "none",
        milestoneId: str(p, "milestoneId"),
        projectId: str(p, "projectId"),
        source: oneOf(p["source"], ["linear", "github", "jira"] as const) ?? "linear",
        url: str(p, "url") ?? "",
        assignee: str(p, "assignee"),
        labels: strList(p["labels"]),
      };
      const i = state.tasks.findIndex((t) => t.id === id);
      if (i >= 0) state.tasks[i] = task;
      else state.tasks.push(task);
      return;
    }
    case "PREVIEW.SERVER.STARTED": {
      const url = str(p, "url");
      const port = num(p, "port");
      if (!url || port === null) return;
      state.preview = { url, port, status: "ready" };
      effects.push({ type: "attention", tab: "browser" });
      return;
    }
    case "SIMULATOR.DEVICE.BOOTED": {
      const name = str(p, "name");
      const platform = oneOf(p["platform"], ["ios", "android"] as const);
      if (!name || !platform) return;
      state.simulator = { name, platform, status: "booted" };
      effects.push({ type: "attention", tab: "simulator" });
      return;
    }
    case "PROVIDER_RUN.FINISH.SUCCEEDED":
    case "PROVIDER_RUN.FINISH.FAILED": {
      // Live Usage history: per-model harness records when split (plus any unattributed residual
      // so Desktop always matches the authoritative turn tokens & cost), else one turn row.
      const isSuccess = ev.type === "PROVIDER_RUN.FINISH.SUCCEEDED";
      const usage = p["usage"] && typeof p["usage"] === "object" ? (p["usage"] as Payload) : null;
      const account = str(p, "accountId");
      if (!usage || !account) return;
      // Only a provider-reported model names the actual model; legacy `selected`, `catalog`,
      // `account_default`, `unresolved`, or absent `modelSource` all normalize to `"unknown"`
      // to match daemon totals and CLI timing.
      const modelSource = str(p, "modelSource");
      const actualModel = modelSource === "reported" ? str(p, "actualModel") : undefined;
      const model = modelSource === "reported" ? (actualModel ?? "unknown") : "unknown";
      const baseId = ev.event_id || ev.seq;
      const provider = account.split(/[:/]/)[0] || account;
      const session = str(p, "workflowId") ?? ev.correlation_id;
      const costNotes = Array.isArray(p["costNotes"]) ? (p["costNotes"] as unknown[]) : [];
      const turnIncomplete = costNotes.some((n) => n === "incomplete_pricing" || n === "price_unknown");
      const rawCostSource = str(p, "costSource");
      const turnCostSource =
        rawCostSource === "provider_reported" || rawCostSource === "model_priced" || rawCostSource === "unpriced"
          ? rawCostSource
          : undefined;
      const turnCostMicros = num(p, "costMicros");
      const turnCostUsdStr = str(p, "costUsd");
      const parsedTurnCostUsd =
        turnCostMicros !== null
          ? turnCostMicros / 1e6
          : turnCostUsdStr !== null && Number.isFinite(Number(turnCostUsdStr))
            ? Number(turnCostUsdStr)
            : undefined;
      const topInput = num(usage, "input_tokens") ?? 0;
      const topOutput = (num(usage, "output_tokens") ?? 0) + (num(usage, "reasoning_tokens") ?? 0);
      const topCacheRead = num(usage, "cached_input_tokens") ?? 0;
      const topCacheWrite = num(usage, "cache_write_input_tokens") ?? 0;
      const rawSplits = Array.isArray(p["modelUsage"]) ? (p["modelUsage"] as unknown[]) : [];
      const validSplits = rawSplits.filter(
        (entry): entry is Payload => typeof entry === "object" && entry !== null && typeof (entry as Payload)["model"] === "string",
      );
      let turnSplitMismatch = costNotes.includes("split_mismatch");
      if (validSplits.length > 0 && turnCostSource === "provider_reported" && parsedTurnCostUsd !== undefined && !turnSplitMismatch) {
        let anyEntryCost = false;
        let anyEntryUnpriced = false;
        let entryCostSum = 0;
        for (const entry of validSplits) {
          const entryMicros = num(entry, "cost_micros");
          const entryCostStr = str(entry, "cost_usd");
          const entryUsd =
            entryMicros !== null
              ? entryMicros / 1e6
              : entryCostStr !== null && Number.isFinite(Number(entryCostStr))
                ? Number(entryCostStr)
                : null;
          if (entryUsd !== null) {
            anyEntryCost = true;
            entryCostSum += entryUsd;
          } else {
            anyEntryUnpriced = true;
          }
        }
        if (anyEntryCost && (Math.abs(entryCostSum - parsedTurnCostUsd) > 1e-6 || anyEntryUnpriced)) {
          turnSplitMismatch = true;
        }
      }
      const turnMeta =
        turnCostSource !== undefined || parsedTurnCostUsd !== undefined
          ? {
              turnCostUsd: parsedTurnCostUsd ?? null,
              ...(turnCostSource !== undefined ? { turnCostSource } : {}),
              ...(turnIncomplete ? { turnIncompletePricing: true } : {}),
              ...(turnSplitMismatch ? { turnSplitMismatch: true } : {}),
            }
          : {};
      if (validSplits.length > 0) {
        let splitInput = 0;
        let splitOutput = 0;
        let splitCacheRead = 0;
        let splitCacheWrite = 0;
        for (let idx = 0; idx < validSplits.length; idx++) {
          const entry = validSplits[idx]!;
          const entryModel = str(entry, "model") ?? "unknown";
          const entryUsage = entry["usage"] && typeof entry["usage"] === "object" ? (entry["usage"] as Payload) : {};
          const eIn = num(entryUsage, "input_tokens") ?? 0;
          const eOut = (num(entryUsage, "output_tokens") ?? 0) + (num(entryUsage, "reasoning_tokens") ?? 0);
          const eCr = num(entryUsage, "cached_input_tokens") ?? 0;
          const eCw = num(entryUsage, "cache_write_input_tokens") ?? 0;
          splitInput += eIn;
          splitOutput += eOut;
          splitCacheRead += eCr;
          splitCacheWrite += eCw;
          const entryMicros = num(entry, "cost_micros");
          const entryCostStr = str(entry, "cost_usd");
          const entryUsd =
            entryMicros !== null
              ? entryMicros / 1e6
              : entryCostStr !== null && Number.isFinite(Number(entryCostStr))
                ? Number(entryCostStr)
                : null;
          const rawEntrySource = str(entry, "cost_source");
          const entrySource =
            rawEntrySource === "provider_reported" || rawEntrySource === "model_priced" || rawEntrySource === "unpriced"
              ? rawEntrySource
              : entryUsd !== null
                ? "model_priced"
                : "unpriced";
          state.usage.push({
            id: `${baseId}:${idx}`,
            turnId: baseId,
            at: at(ev),
            provider,
            account,
            environment: "local",
            model: entryModel,
            input: eIn,
            output: eOut,
            cacheRead: eCr,
            cacheWrite: eCw,
            speed: "standard",
            session,
            storedCostUsd: entryUsd,
            costSource: entrySource,
            ...(entrySource === "unpriced" ? { incompletePricing: true } : {}),
            ...turnMeta,
          });
        }
        // Keep any unattributed token residual as its own `"unknown"` entry (never synthesize
        // per-model cost shares — Desktop totals use the single authoritative `turnCostUsd`).
        const remInput = Math.max(0, topInput - splitInput);
        const remOutput = Math.max(0, topOutput - splitOutput);
        const remCacheRead = Math.max(0, topCacheRead - splitCacheRead);
        const remCacheWrite = Math.max(0, topCacheWrite - splitCacheWrite);
        const hasTokenRem = remInput + remOutput + remCacheRead + remCacheWrite > 0;
        if (hasTokenRem) {
          state.usage.push({
            id: `${baseId}:unattributed`,
            turnId: baseId,
            at: at(ev),
            provider,
            account,
            environment: "local",
            model: "unknown",
            input: remInput,
            output: remOutput,
            cacheRead: remCacheRead,
            cacheWrite: remCacheWrite,
            speed: "standard",
            session,
            storedCostUsd: null,
            costSource: "unpriced",
            incompletePricing: true,
            ...turnMeta,
          });
        }
      } else {
        const reportedUsd = num(usage, "cost_usd");
        state.usage.push({
          id: baseId,
          turnId: baseId,
          at: at(ev),
          provider,
          account,
          environment: "local",
          model,
          // TokenUsage counts cached input separately from input_tokens; reasoning is output.
          input: topInput,
          output: topOutput,
          cacheRead: topCacheRead,
          cacheWrite: topCacheWrite,
          speed: "standard",
          session,
          reportedUsd,
          ...(turnCostSource !== undefined || parsedTurnCostUsd !== undefined
            ? {
                storedCostUsd: parsedTurnCostUsd ?? null,
                ...(turnCostSource !== undefined ? { costSource: turnCostSource } : {}),
              }
            : {}),
          ...(turnIncomplete ? { incompletePricing: true } : {}),
          ...turnMeta,
        });
      }
      if (state.usage.length > MAX_USAGE_RECORDS) state.usage.splice(0, state.usage.length - MAX_USAGE_RECORDS);
      if (isSuccess && account !== "TypeSafe/Jev" && ev.correlation_id) {
        const match = [...state.decisionEvaluations]
          .reverse()
          .find((d) => d.correlationId === ev.correlation_id && d.pointId === "P3");
        if (match) {
          match.outcome = {
            ...match.outcome,
            ...(actualModel ? { actualModel } : {}),
            ...(str(p, "why_this_model") ? { whyThisModel: str(p, "why_this_model") } : {}),
          };
        }
      }
      return;
    }
    case "WORKFLOW.RUN.STARTED": {
      const run = ensureWorkflowRun(state, ev, p, "running");
      if (!run) return;
      // A kept repository search started: its line gives way to the search that is going.
      if (p["definition_id"] === REPOS_DISCOVER_FLOW && state.repoSearchHeld[run.projectId]) {
        delete state.repoSearchHeld[run.projectId];
        state.repoDiscovery[run.projectId] = { workflowId: run.workflowId, status: "running", failed: false };
      }
      run.status = "running";
      markCompletionClosed(state, run.workflowId);
      delete run.failure;
      delete run.reason;
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.RUN.WAITING":
    case "WORKFLOW.RUN.ESCALATED": {
      const isEscalated = ev.type === "WORKFLOW.RUN.ESCALATED";
      const run = ensureWorkflowRun(state, ev, p, isEscalated ? "escalated" : "waiting");
      if (!run) return;
      run.status = isEscalated ? "escalated" : "waiting";
      const stageId = str(p, "stage_id") ?? run.currentStageId;
      const reason = str(p, "reason");
      if (reason) run.reason = reason;
      if (p["gate"] === "limits") {
        const accounts = Array.isArray(p["accounts"]) ? p["accounts"].filter((a): a is string => typeof a === "string") : [];
        const accountIds = Array.isArray(p["accountIds"]) ? p["accountIds"].filter((a): a is string => typeof a === "string") : [];
        run.waitingForLimits = { accounts, accountIds, resumesAt: num(p, "resumesAtMs"), canAutoCheck: p["canAutoCheck"] !== false };
      } else {
        delete run.waitingForLimits;
      }
      if (p["gate"] === "flow_off") {
        const store = flowWaitStore(str(p, "reason"));
        run.waitingForFlow = { run: p["run"] === "debug" ? "debug" : "coding", ...(store ? { store } : {}) };
      } else {
        delete run.waitingForFlow;
      }
      // Waiting on its own coding run is not waiting on you (older events carry no `waiting_on`).
      // Asking you or stalled, it is still followed: its next step says it works again.
      const coding = p["coding"] && typeof p["coding"] === "object" ? (p["coding"] as Payload) : null;
      const codingRun = { kind: (coding && str(coding, "kind")) ?? "coding", step: coding ? str(coding, "step") : null };
      // A capped replay can start at the wait. Its bookmark identifies the root
      // run, but the provider may have started work before this event was written.
      if (p["gate"] === "devrun" || p["waiting_on"] === "coding") {
        const attempts = run.delegatedAttempts ??= {};
        const runId = str(p, "bookmark_id");
        if (runId && attempts.coding?.runId !== runId) {
          if (attempts.coding) delete attempts.debug;
          attempts.coding = { runId };
        }
      }
      clearCodingRun(run);
      if (!isEscalated && p["held_for"] === "orchestrator") {
        // A question held for the Orchestrator is not yours yet: the run works on.
        run.heldForOrchestrator = true;
      } else if (!isEscalated && p["waiting_on"] === "coding") {
        run.codingWait = codingRun;
      } else if (!isEscalated && p["gate"] === "devrun" && p["waiting_on"] === "person") {
        run.codingAsks = codingRun;
      } else if (!isEscalated && p["gate"] === "devrun" && p["waiting_on"] === "stalled") {
        run.codingStalled =
          coding && str(coding, "stalled_reason") === "update_required" ? { ...codingRun, updateRequired: true } : codingRun;
      }
      if (stageId) {
        run.currentStageId = stageId;
        const meta = workflowStageMeta(stageId);
        run.stages[stageId] = {
          ...(run.stages[stageId] ?? { stageId, title: meta.title, status: "waiting" }),
          stageId,
          title: meta.title,
          status: "waiting",
        };
        upsertWorkflowStageSubThread(state, {
          workflowId: run.workflowId,
          projectId: run.projectId,
          stageId,
          status: isEscalated ? "waiting" : waitingStageStatus(run),
        });
      }
      syncProjectWorkflowStatus(state, run.projectId);
      if (isEscalated) effects.push({ type: "attention", tab: "lawh" });
      return;
    }
    case "MACHINE.LOAD.HELD": {
      // A heavy step at the load gate. Only a run already known shows it; a step of no run
      // (Tamma's own) has nowhere to show.
      const workflowId = str(p, "workflowId") ?? tag(ev, "workflowId");
      const run = workflowId ? state.workflowRuns[workflowId] : undefined;
      if (!run) return;
      const outcome = str(p, "outcome");
      if (outcome === "held") {
        const over = Array.isArray(p["over"]) ? p["over"].filter((l): l is string => typeof l === "string") : [];
        run.waitingForMachine = { limits: over };
      } else if (outcome && MACHINE_GATE_ENDS.has(outcome)) {
        endMachineWait(state, run);
      } else {
        return;
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.RUN.RESUMED": {
      const run = ensureWorkflowRun(state, ev, p, "running");
      if (!run) return;
      run.status = "running";
      markCompletionClosed(state, run.workflowId);
      delete run.failure;
      delete run.reason;
      delete run.waitingForLimits;
      delete run.waitingForFlow;
      clearCodingRun(run);
      const stageId = str(p, "stage_id") ?? run.currentStageId;
      if (stageId) {
        run.currentStageId = stageId;
        const meta = workflowStageMeta(stageId);
        run.stages[stageId] = {
          ...(run.stages[stageId] ?? { stageId, title: meta.title, status: "running" }),
          stageId,
          title: meta.title,
          status: "running",
        };
        delete run.stages[stageId].failure;
        upsertWorkflowStageSubThread(state, {
          workflowId: run.workflowId,
          projectId: run.projectId,
          stageId,
          status: "running",
        });
      } else {
        for (const sub of state.subThreads) {
          if (sub.workflowId === run.workflowId && (sub.status === "error" || sub.status === "waiting")) {
            sub.status = "running";
            delete sub.failure;
          }
        }
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.STAGE.COMPLETED": {
      const run = ensureWorkflowRun(state, ev, p, "running");
      if (!run) return;
      // A stage that completes leaves whatever it waited on: the run goes on.
      if (run.status === "waiting") run.status = "running";
      clearCodingRun(run);
      const stageId = str(p, "stage_id");
      if (stageId) {
        const meta = workflowStageMeta(stageId);
        const docId = str(p, "document_id");
        run.stages[stageId] = {
          stageId,
          title: meta.title,
          status: "done",
          ...(docId ? { documentId: docId } : {}),
        };
        if (run.currentStageId === stageId) run.currentStageId = null;
        upsertWorkflowStageSubThread(state, {
          workflowId: run.workflowId,
          projectId: run.projectId,
          stageId,
          status: "done",
        });
        // Review stages commit settlements. Implementation also writes replies to the
        // previous diff review before the next review starts.
        const reviewKind = stageId === "plan" ? "plan" : stageId === "diff_review" || stageId === "implement" ? "diff" : null;
        if (reviewKind) {
          const row = state.threads[run.projectId]?.find((item) =>
            item.kind === "review" && item.workflowId === run.workflowId && item.reviewKind === reviewKind,
          );
          if (row?.kind === "review") row.version = ev.event_id;
        }
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.STAGE.FAILED": {
      const run = ensureWorkflowRun(state, ev, p, "failed");
      if (!run) return;
      run.status = "failed";
      clearCodingRun(run);
      endMachineWait(state, run);
      const failure = parseFailure(p["failure"]) ?? (str(p, "message") ? { code: str(p, "error_code") ?? "", message: str(p, "message")!, details: undefined } : undefined);
      if (failure) run.failure = failure;
      const stageId = str(p, "stage_id") ?? run.currentStageId;
      if (stageId) {
        run.currentStageId = stageId;
        const meta = workflowStageMeta(stageId);
        run.stages[stageId] = {
          stageId,
          title: meta.title,
          status: "error",
          ...(failure ? { failure } : {}),
        };
        upsertWorkflowStageSubThread(state, {
          workflowId: run.workflowId,
          projectId: run.projectId,
          stageId,
          status: "error",
          ...(failure ? { failure } : {}),
        });
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.RUN.FAILED": {
      const run = ensureWorkflowRun(state, ev, p, "failed");
      if (!run) return;
      run.status = "failed";
      clearCodingRun(run);
      endMachineWait(state, run);
      const failure =
        parseFailure(p["failure"]) ??
        (str(p, "message") ? { code: str(p, "error_code") ?? "", message: str(p, "message")!, details: undefined } : undefined);
      if (failure) run.failure = failure;
      const stageId = str(obj(p["failure"]), "stage_id") ?? str(p, "stage_id") ?? run.currentStageId;
      if (stageId) {
        run.currentStageId = stageId;
        const meta = workflowStageMeta(stageId);
        run.stages[stageId] = {
          stageId,
          title: meta.title,
          status: "error",
          ...(failure ? { failure } : {}),
        };
        upsertWorkflowStageSubThread(state, {
          workflowId: run.workflowId,
          projectId: run.projectId,
          stageId,
          status: "error",
          ...(failure ? { failure } : {}),
        });
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.RUN.COMPLETED":
    case "WORKFLOW.RUN.CANCELLED":
    case "WORKFLOW.RUN.REJECTED": {
      const targetStatus: WorkflowRunStatus =
        ev.type === "WORKFLOW.RUN.COMPLETED"
          ? (p["dry_run"] === true || p["status"] === "dry_run_completed" ? "dry_run_completed" : "completed")
          : ev.type === "WORKFLOW.RUN.CANCELLED"
            ? "cancelled"
            : "rejected";
      const run = ensureWorkflowRun(state, ev, p, targetStatus);
      if (!run) return;
      run.status = targetStatus;
      markCompletionClosed(state, run.workflowId);
      run.currentStageId = null;
      clearCodingRun(run);
      endMachineWait(state, run);
      const reason = str(p, "reason");
      if (reason) run.reason = reason;
      for (const st of Object.values(run.stages)) {
        if (st.status !== "done") st.status = "done";
      }
      for (const sub of state.subThreads) {
        if (sub.workflowId === run.workflowId && sub.status !== "done") {
          sub.status = "done";
          delete sub.failure;
        }
      }
      syncProjectWorkflowStatus(state, run.projectId);
      return;
    }
    case "WORKFLOW.EFFECT.COMPLETED": {
      const project = str(p, "project_id");
      const base = str(p, "local_merge_base");
      if (project && base) state.localMergeBases[project] = base;
      return;
    }
    case "WORKFLOW.VISUAL_VERIFY.COMPLETED": {
      const workflowId = str(p, "workflow_id");
      if (!workflowId) return;
      const run = state.workflowRuns[workflowId];
      const projectId = str(p, "project_id") ?? run?.projectId ?? "default";
      const stageId = str(p, "stage_id") ?? "visual_verify";
      const passed = bool(p, "passed") ?? false;
      const skipped = bool(p, "skipped") ?? false;
      const blocksCompletion = bool(p, "blocks_completion") ?? (!passed && !skipped);
      const summary = str(p, "summary");
      const skipReason = str(p, "skip_reason");
      const executor = str(p, "executor") ?? "tamma";
      upsertWorkflowStageSubThread(state, {
        workflowId,
        projectId,
        stageId,
        agent: executor,
        status: blocksCompletion && !skipped ? "error" : "done",
        ...(blocksCompletion && !skipped
          ? {
              failure: {
                code: "VISUAL_VERIFY.FAILED",
                message: summary ?? "Screen checks found problems that block completion.",
                details: { finding_count: p["finding_count"], screenshot_count: p["screenshot_count"] },
              },
            }
          : {}),
      });
      const subId = `${workflowId}:${stageId}`;
      const sub = state.subThreads.find((s) => s.id === subId);
      if (sub) {
        const text =
          summary ??
          (skipped
            ? `Screen checks skipped: ${skipReason ?? "not applicable"}`
            : passed
              ? "App screens passed visual checks."
              : "App screen checks found problems on the app's screens.");
        if (!sub.lines.some((l) => l.id === ev.event_id || l.text === text)) {
          sub.lines.push({
            id: ev.event_id,
            who: "tool",
            text,
            at: at(ev),
          });
        }
        const acceptances = Array.isArray(p["acceptances"]) ? (p["acceptances"] as Payload[]) : [];
        for (const [idx, acc] of acceptances.entries()) {
          const findingId = str(acc, "finding_id");
          const acceptedBy = str(acc, "accepted_by");
          const reason = str(acc, "reason");
          if (!findingId || !acceptedBy) continue;
          const accText = reason
            ? `Accepted ${findingId} by ${acceptedBy}: ${reason}`
            : `Accepted ${findingId} by ${acceptedBy}`;
          if (!sub.lines.some((l) => l.text === accText)) {
            sub.lines.push({
              id: `${ev.event_id}:acc:${idx}`,
              who: "user",
              text: accText,
              at: at(ev),
            });
          }
        }
      }
      syncProjectWorkflowStatus(state, projectId);
      return;
    }
    case "WORKFLOW.COMPLETION.CHECKED": {
      const workflowId = str(p, "workflow_id");
      const verdict = oneOf<CompletionVerdict>(p["verdict"], [
        "all_done",
        "done_with_outside_checks",
        "not_finished",
        "ready_to_merge",
      ] as const);
      if (!workflowId || !verdict) return;
      const checks: CompletionCheck[] = Array.isArray(p["checks"])
        ? (p["checks"] as unknown[]).flatMap((raw): CompletionCheck[] => {
            if (!raw || typeof raw !== "object" || Array.isArray(raw)) return [];
            const c = raw as Payload;
            const id = str(c, "id");
            const ok = bool(c, "ok");
            if (!id || ok === null) return [];
            const open = Array.isArray(c["open"])
              ? (c["open"] as unknown[]).filter((item): item is string => typeof item === "string" && item.trim().length > 0)
              : [];
            return [{ id, ok, reason: typeof c["reason"] === "string" ? c["reason"] : "", ...(open.length ? { open } : {}), ...(typeof c["code"] === "string" ? { code: c["code"] } : {}) }];
          })
        : [];
      const askedItems: CompletionAskedItem[] = Array.isArray(p["asked_items"])
        ? (p["asked_items"] as unknown[]).flatMap((raw): CompletionAskedItem[] => {
            if (!raw || typeof raw !== "object" || Array.isArray(raw)) return [];
            const a = raw as Payload;
            const text = str(a, "text");
            const done = bool(a, "done");
            if (!text || done === null) return [];
            const cannotCheckHere = bool(a, "cannot_check_here") === true;
            const reason = str(a, "reason")?.trim() ?? "";
            const dependency = str(a, "dependency")?.trim() ?? "";
            const limitation = str(a, "limitation")?.trim() ?? "";
            if (!done && cannotCheckHere && reason.length > 0) {
              return [{
                text,
                done,
                cannotCheckHere: true,
                ...(dependency ? { dependency } : {}),
                ...(limitation ? { limitation } : {}),
                reason,
              }];
            }
            return [{ text, done }];
          })
        : [];
      const cannotCheckHere: CompletionCannotCheckHereItem[] = Array.isArray(p["cannot_check_here"])
        ? (p["cannot_check_here"] as unknown[]).flatMap((raw): CompletionCannotCheckHereItem[] => {
            if (!raw || typeof raw !== "object" || Array.isArray(raw)) return [];
            const c = raw as Payload;
            const text = str(c, "text")?.trim() ?? "";
            const reason = str(c, "reason")?.trim() ?? "";
            const dependency = str(c, "dependency")?.trim() ?? "";
            const limitation = str(c, "limitation")?.trim() ?? "";
            if (!text || !reason) return [];
            return [{
              text,
              ...(dependency ? { dependency } : {}),
              ...(limitation ? { limitation } : {}),
              reason,
            }];
          })
        : [];
      const missingItems: string[] = Array.isArray(p["missing_items"])
        ? (p["missing_items"] as unknown[])
            .filter((raw): raw is string => typeof raw === "string" && raw.trim().length > 0)
            .map((s) => s.trim())
        : askedItems
            .filter((item) => !item.done && !(item.cannotCheckHere === true && Boolean(item.reason?.trim())))
            .map((item) => item.text);
      const summary = typeof p["summary"] === "string" ? p["summary"].trim() : "";
      let nextStep: CompletionNextStep | null = null;
      if (p["next_step"] && typeof p["next_step"] === "object" && !Array.isArray(p["next_step"])) {
        const ns = p["next_step"] as Payload;
        const label = str(ns, "label");
        const action = oneOf<CompletionNextAction>(ns["action"], [
          "rerun_tests",
          "address_review",
          "continue",
          "answer_decision",
          "merge_branch",
        ] as const);
        const command = str(ns, "command");
        if (label && action) nextStep = command ? { label, action, command } : { label, action };
      }
      let readyToMerge: ReadyToMerge | null = null;
      if (p["ready_to_merge"] && typeof p["ready_to_merge"] === "object" && !Array.isArray(p["ready_to_merge"])) {
        const r = p["ready_to_merge"] as Payload;
        const branch = str(r, "branch");
        const command = str(r, "command");
        if (branch && command) readyToMerge = { branch, command, message: str(r, "message") ?? "" };
      }
      const projectId =
        str(p, "projectId") ??
        str(p, "project_id") ??
        tag(ev, "projectId") ??
        tag(ev, "project_id") ??
        state.subThreads.find((s) => s.workflowId === workflowId)?.projectId ??
        Object.entries(state.threads).find(([, rows]) =>
          rows.some(
            (row) =>
              (row.kind === "activity" && row.runId === workflowId) ||
              (row.kind === "review" && row.workflowId === workflowId),
          ),
        )?.[0] ??
        state.decisions.find((d) => d.workflowId === workflowId)?.projectId ??
        state.activeProjectId ??
        null;
      const overriddenChecks = Array.isArray(p["overridden_checks"])
        ? (p["overridden_checks"] as unknown[])
            .filter((raw): raw is string => typeof raw === "string" && raw.trim().length > 0)
            .map((s) => s.trim())
        : [];
      const item: RunCompletionItem = {
        kind: "completion",
        id: `completion-${workflowId}`,
        workflowId,
        projectId,
        verdict,
        checks,
        askedItems,
        missingItems,
        ...(cannotCheckHere.length ? { cannotCheckHere } : {}),
        summary,
        nextStep,
        readyToMerge,
        ...(overriddenChecks.length ? { overriddenChecks } : {}),
        at: at(ev),
      };
      state.completions[workflowId] = item;
      if (projectId) {
        // A later check of the same run is news: it goes to the end, not back where the first one was.
        const thread = state.threads[projectId];
        if (thread) state.threads[projectId] = thread.filter((row) => row.id !== item.id);
        pushThread(state, projectId, item);
      }
      return;
    }
    case "WORKFLOW.COMPLETION.OVERRIDDEN": {
      const workflowId = str(p, "workflow_id");
      if (!workflowId) return;
      const overriddenChecks = Array.isArray(p["overridden_checks"])
        ? (p["overridden_checks"] as unknown[])
            .filter((raw): raw is string => typeof raw === "string" && raw.trim().length > 0)
            .map((s) => s.trim())
        : [];
      const existing = state.completions[workflowId];
      if (existing) {
        existing.closed = true;
        if (overriddenChecks.length) {
          existing.overriddenChecks = [...new Set([...(existing.overriddenChecks ?? []), ...overriddenChecks])];
        }
      }
      return;
    }
    case "THREAD.MESSAGE.DELIVERED": {
      const id = str(p, "messageId");
      if (id) state.steerReceipts[id] ??= {};
      return;
    }
    case "PROVIDER_RUN.TURN.STREAMED": {
      const event = obj(p["event"]);
      if (event["type"] === "steer_delivered") {
        const id = str(event, "message_id");
        if (id) state.steerReceipts[id] ??= {};
      } else if (event["type"] === "turn_finished") {
        const reply = str(obj(event["result"]), "output");
        for (const id of strList(event["consumed_steers"])) {
          state.steerReceipts[id] = reply ? { reply } : {};
          for (const thread of Object.values(state.threads)) {
            const card = thread.find(item => item.id === `iv-${id}`);
            if (card?.kind === "intervention" && reply) card.agentReply = reply;
          }
        }
      }
      return;
    }
    case "CHECKPOINT.CAPTURE.SUCCEEDED": {
      const cp = checkpointFromEvent(p, at(ev));
      if (!cp) return;
      const i = state.checkpoints.findIndex((c) => c.id === cp.id);
      if (i >= 0) state.checkpoints[i] = cp;
      else state.checkpoints.push(cp);
      if (state.checkpoints.length > MAX_CHECKPOINTS) state.checkpoints.splice(0, state.checkpoints.length - MAX_CHECKPOINTS);
      return;
    }
    case "CHECKPOINT.RESTORE.SUCCEEDED": {
      const id = str(p, "checkpoint_id");
      const cp = id ? state.checkpoints.find((c) => c.id === id) : undefined;
      if (cp) cp.state = "restored";
      return;
    }
    case "DEVICE.PAIRING.REQUESTED": {
      const requestId = str(p, "requestId") ?? str(p, "request_id");
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!requestId || !deviceId) return;
      recordDevicePairingRequested(
        state,
        {
          requestId,
          deviceId,
          label: str(p, "label") ?? deviceId,
          platform: str(p, "platform") ?? "unknown",
          jktPrefix: str(p, "jktPrefix") ?? "",
          sas: str(p, "sas"),
          expiresAt: num(p, "expiresAt"),
          requestedAt: num(p, "requestedAt") ?? at(ev),
        },
        effects,
      );
      return;
    }
    case "DEVICE.PAIRING.APPROVED": {
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!deviceId) return;
      recordDevicePairingApproved(state, {
        deviceId,
        label: str(p, "label") ?? deviceId,
        platform: str(p, "platform") ?? "unknown",
        jkt: str(p, "jkt") ?? "",
        noiseFingerprint: str(p, "noiseFingerprint") ?? "",
        generation: num(p, "generation") ?? 1,
        approvedAt: num(p, "approvedAt") ?? at(ev),
      });
      return;
    }
    case "DEVICE.PAIRING.REJECTED":
    case "DEVICE.PAIRING.EXPIRED": {
      const requestId = str(p, "requestId") ?? str(p, "request_id");
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!requestId && !deviceId) return;
      recordDevicePairingRemoved(state, requestId, deviceId);
      return;
    }
    case "DEVICE.SESSION.STARTED": {
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!deviceId) return;
      recordDeviceSessionStarted(state, deviceId, num(p, "lastSessionAt") ?? at(ev), num(p, "generation"));
      return;
    }
    case "DEVICE.ACCESS.REVOKED": {
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!deviceId) return;
      recordDeviceAccessRevoked(state, deviceId, num(p, "revokedAt") ?? at(ev), num(p, "generation"));
      return;
    }
    case "DEVICE.ACCESS.RESTORED": {
      const deviceId = str(p, "device_id") ?? str(p, "deviceId") ?? tag(ev, "deviceId");
      if (!deviceId) return;
      const status = oneOf(p["status"], ["active", "revoked", "repair_required"] as const satisfies readonly DeviceStatus[]) ?? "repair_required";
      recordDeviceAccessRestored(state, deviceId, status, num(p, "generation"));
      return;
    }
    case "REMOTE.ROUTE.SELECTED": {
      const kind = oneOf(p["kind"], ["lan", "tailscale", "tunnel", "relay"] as const satisfies readonly RemoteRouteKind[]);
      recordRemoteRouteSelected(state, kind, num(p, "generation"));
      return;
    }
    case "REMOTE.INVITATION.CREATED": {
      state.deviceSyncVersion += 1;
      return;
    }
    case "DECISION.EVALUATE.COMPLETED": {
      const pointId = str(p, "point_id");
      if (!pointId) return;
      const id = ev.event_id || ev.seq;
      if (state.decisionEvaluations.some((d) => d.id === id)) return;
      const rawAnswers = obj(p["answers"]);
      const answers: Record<string, DecisionAnswer> = {};
      for (const [qName, rawAns] of Object.entries(rawAnswers)) {
        const a = obj(rawAns);
        const kind = str(a, "type");
        if (kind === "noul") {
          const noul = num(a, "noul");
          if (noul !== null) answers[qName] = { type: "noul", noul };
        } else if (kind === "choice") {
          const choice = str(a, "choice");
          const confidence = num(a, "confidence");
          if (choice && confidence !== null) {
            const probabilities: Record<string, number> = {};
            for (const [k, v] of Object.entries(obj(a["probabilities"]))) {
              if (typeof v === "number" && Number.isFinite(v)) probabilities[k] = v;
            }
            answers[qName] = { type: "choice", choice, confidence, probabilities };
          }
        } else if (kind === "score") {
          const score = num(a, "score");
          const confidence = num(a, "confidence");
          if (score !== null && confidence !== null) {
            const probabilities: Record<string, number> = {};
            for (const [k, v] of Object.entries(obj(a["probabilities"]))) {
              if (typeof v === "number" && Number.isFinite(v)) probabilities[k] = v;
            }
            answers[qName] = { type: "score", score, confidence, probabilities };
          }
        }
      }
      const mode: DecisionMode = oneOf(p["mode"], DECISION_MODES) ?? "off";
      const record: DecisionEvaluationRecord = {
        id,
        at: at(ev),
        correlationId: ev.correlation_id || str(p, "operation_id"),
        pointId,
        mode,
        answers,
        chosenAction: str(p, "chosen_action") ?? "baseline",
        engine: str(p, "engine") ?? "rules",
        fallbackReason: str(p, "fallback_reason"),
        model: str(p, "model"),
        latencyMs: num(p, "latency_ms") ?? 0,
        inputTokens: num(p, "input_tokens") ?? 0,
        costUsd: num(p, "cost_usd") ?? 0,
      };
      state.decisionEvaluations.push(record);
      if (state.decisionEvaluations.length > MAX_DECISION_EVALUATIONS) {
        state.decisionEvaluations.splice(0, state.decisionEvaluations.length - MAX_DECISION_EVALUATIONS);
      }
      return;
    }
    case "PROVIDER_FAILOVER.SELECT.SUCCEEDED": {
      const opId = str(p, "operation_id") ?? ev.correlation_id;
      if (!opId) return;
      const model = str(p, "model") ?? str(p, "selected_model");
      const why = str(p, "why_this_model");
      if (!model && !why) return;
      const match = [...state.decisionEvaluations]
        .reverse()
        .find((d) => d.correlationId === opId && d.pointId === "P3");
      if (match) {
        match.outcome = {
          ...match.outcome,
          // The selection, not the model that ran: that is only what FINISH reports.
          ...(model ? { selectedModel: model } : {}),
          ...(why ? { whyThisModel: why } : {}),
        };
      }
      return;
    }
    case "WORKTREE.SETUP.RESULT": {
      state.worktreeSetupRevision += 1;
      const blockedCount = p["blocked_hosts_count"];
      if (p["outcome"] === "ready" && typeof blockedCount === "number" && blockedCount > 0) {
        effects.push({ type: "install_hosts.optional_blocked", count: Math.trunc(blockedCount) });
      }
      return;
    }
    default:
      // WORKSPACE.DIFF.CAPTURED carries blob refs resolved by D5-4's diff reader;
      // unrecognised types stay visible in the DCB log only.
      return;
  }
}

/** Apply a `tammad.events` batch: dedupe by seq, keep a bounded raw log. */
export function applyStoredEvents(
  state: DaemonState,
  events: readonly StoredEvent[],
  reset: boolean,
  effects: Effect[],
  replay = reset,
): void {
  if (reset) resetLiveProjection(state);
  const suppressTransients = reset || replay;
  const testCommandCards = new Set<string>();
  const clarificationCards = new Set<string>();
  const hookCards = new Set<string>();
  const escalationCards = new Set<string>();
  const chatQuestions = new Set<string>();
  const eventEffects: Effect[] = suppressTransients ? [] : effects;
  for (const ev of events) {
    if (typeof ev?.seq !== "string" || typeof ev.type !== "string") continue;
    const isBootstrap =
      reset && ev.seq === "0" && typeof ev.event_id === "string" && ev.event_id.startsWith("bootstrap:");
    if (!isBootstrap) {
      if (!seqGreater(ev.seq, state.lastSeq)) continue;
      state.lastSeq = ev.seq;
      state.dcb.push(ev);
    }
    projectStoredEvent(state, ev, eventEffects);
    if (!suppressTransients && ev.type === "ORC.MESSAGE.APPENDED" && ev.payload?.["asks"] === true) {
      chatQuestions.add(ev.event_id);
    }
    if (ev.type === "LAWH.DECISION.PUBLISHED" && ev.payload && typeof ev.payload === "object" && (ev.payload as Payload)["taskKind"] === "test_command") {
      const id = str(ev.payload as Payload, "decisionId");
      if (id) testCommandCards.add(id);
    }
    // Hook file names, clarification questions, and detailed escalation evidence can come from the local task inbox.
    if (ev.type === "LAWH.DECISION.PUBLISHED" && ev.payload && typeof ev.payload === "object") {
      const p = ev.payload as Payload;
      const id = str(p, "decisionId");
      if (id && p["taskKind"] === "clarification") clarificationCards.add(id);
      if (id && p["taskKind"] === "escalation") escalationCards.add(id);
      const sub = (ev.payload as Payload)["subject"];
      if (sub && typeof sub === "object" && (sub as Payload)["kind"] === "git-commit-push" && (sub as Payload)["id"] === "hooks") {
        if (id) hookCards.add(id);
      }
    }
    if (!suppressTransients && ev.type === "PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED" && !effects.some((e) => e.type === "roles.appended")) {
      effects.push({ type: "roles.appended" });
    }
    if (!suppressTransients && ev.type === "PROVIDER.ACCOUNT.LOGIN_COMPLETED" && ev.payload && typeof ev.payload === "object") {
      const id = str(ev.payload as Payload, "accountId");
      if (id && (ev.payload as Payload)["verified"] === true) effects.push({type: "limits.check", id});
    }
    // Limits changed: the bars, badges and "Out until" read the fresh snapshot (once per batch).
    // Also when an account is changed (turned off, signed out) or removed, and when the
    // Orchestrator reports a provider problem, so the status bar agrees with the chat.
    const limitsChanged =
      ev.type === "PROVIDER_RUN.FINISH.SUCCEEDED" ||
      ev.type.startsWith("PROVIDER.LIMIT.") ||
      ev.type.startsWith("PROVIDER.QUOTA.") ||
      ev.type === "PROVIDER.ACCOUNT.UPDATED" ||
      ev.type === "PROVIDER.ACCOUNT.REMOVED" ||
      // An account's harness started or stopped hiding Tamma's tools (#677).
      ev.type === "PROVIDER.ACCOUNT.TOOLS_HIDDEN" ||
      (ev.type === "ORC.MESSAGE.APPENDED" && (ev.payload as Payload | undefined)?.["kind"] === "provider.health");
    if (
      !suppressTransients &&
      ev.type === "ORC.MESSAGE.APPENDED" &&
      ev.payload &&
      typeof ev.payload === "object" &&
      (ev.payload as Payload)["kind"] === "tamma_ai.waiting" &&
      str(ev.payload as Payload, "runId") &&
      !effects.some((e) => e.type === "brain.waits.refresh")
    ) {
      effects.push({ type: "brain.waits.refresh" });
    }
    if (!suppressTransients && limitsChanged && !effects.some((e) => e.type === "limits.read")) effects.push({type: "limits.read"});
  }
  // Open Lawh only for a new live question that still needs an answer after the batch.
  if (chatQuestions.size && state.projects.some((p) => p.pendingQuestion && chatQuestions.has(p.pendingQuestion.id))) {
    effects.push({ type: "attention", tab: "lawh" });
  }
  if (suppressTransients) {
    // Replayed history hydrates state and background fetches, never transient toast notifications.
    for (const effect of eventEffects) {
      if (effect.type !== "notice" && effect.type !== "policy" && effect.type !== "announce") {
        effects.push(effect);
      }
    }
  }
  // A test command card's commands never ride in events (they stay on this computer): a card
  // still waiting after this batch reads them from the task inbox, once per batch. A replayed
  // card that was already answered or withdrawn asks for nothing.
  const waiting = new Set<string>();
  for (const id of testCommandCards) {
    const d = decision(state, id);
    if (d && d.status === "pending" && d.lawhStatus !== "withdrawn" && d.testCommandCandidates === undefined && d.workflowId) waiting.add(d.workflowId);
  }
  for (const id of clarificationCards) {
    const d = decision(state, id);
    if (d && d.status === "pending" && d.lawhStatus !== "withdrawn" && (!d.questions || d.questions.length === 0) && d.workflowId) waiting.add(d.workflowId);
  }
  for (const id of hookCards) {
    const d = decision(state, id);
    if (d && d.status === "pending" && d.hookFiles === undefined && d.workflowId) waiting.add(d.workflowId);
  }
  if (waiting.size) effects.push({ type: "tasks.refresh", workflowIds: [...waiting] });
  const escalated = new Set<string>();
  for (const id of escalationCards) {
    const d = decision(state, id);
    if (d?.status === "pending" && d.workflowId) escalated.add(d.workflowId);
  }
  if (escalated.size) effects.push({ type: "tasks.refreshEscalations", workflowIds: [...escalated] });
  if (state.dcb.length > MAX_DCB_LOG) state.dcb.splice(0, state.dcb.length - MAX_DCB_LOG);
}

/** A live session starts from an empty, honest projection. */
export function resetLiveProjection(state: DaemonState): void {
  state.projects = [];
  state.activeProjectId = null;
  state.threads = {};
  state.subThreads = [];
  state.workflowRuns = {};
  state.decisions = [];
  state.accounts = [];
  state.failover = [];
  state.proposals = [];
  state.tasks = [];
  state.milestones = [];
  state.diffs = [];
  state.usage = [];
  state.localMergeBases = {};
  state.steerReceipts = {};
  state.checkpoints = [];
  state.context = null;
  state.policyHistory = [];
  state.completions = {};
  state.actionCatalog = [];
  state.unreadAgentMessages = {};
  state.threadTitles = {};
  state.agentMessaging = { ...DEFAULT_AGENT_MESSAGING_SETTINGS };
  state.fastDecisions = defaultFastDecisionSettings();
  state.fastDecisionKeyPresent = null;
  state.fastDecisionKeyLast4 = null;
  state.decisionEvaluations = [];
  state.pairedDevices = [];
  state.pendingPairings = [];
  state.remoteStatus = null;
  state.remoteSettings = { ...DEFAULT_REMOTE_TRANSPORT_SETTINGS };
  state.deviceSyncVersion = 0;
  state.preview = null;
  state.simulator = null;
  state.config = structuredClone(DEFAULT_CONFIG);
  state.quota = { provider: "—", account: "—", sessionPct: null, weeklyPct: null, level: "unknown" };
  state.dcb = [];
  state.lastSeq = "0";
}
