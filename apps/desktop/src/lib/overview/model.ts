/**
 * Pure, event-driven projection model for the Right-Pane "Overview" tab (D15-26).
 *
 * Derives live status, per-user/agent task grouping, an epics → stories → tasks
 * status tree, an original subway-line queue map (with parallel branches & fan-in),
 * and active spec/design/plan documents directly from `DaemonState`.
 *
 * Never polls, never invents state, and works offline without a Tamma account
 * (hosted Lawh items appear only when `lawhEnabled` is true).
 */
import type { IconName } from "../components/primitives/Icon.svelte";
import type { MessageKey } from "../i18n/catalog.en";
import { flowWaitKey } from "../workflows/flow-wait";
import { i18n, type Params } from "../i18n/i18n.svelte";
import type {
  LawhDecision,
  Milestone,
  OrcItem,
  Project,
  RunCompletionItem,
  SubThread,
  TaskItem,
  WorkflowRunState,
} from "../ipc/types";
import { canonicalRoleOf, roleNameKey, type RoleId } from "../settings/roles";
import type { DaemonState } from "../stores/reducer";
import type { PendingApproval } from "../usage/provider-setup";
import type { ParsedLink } from "./status-answer";
import { flowWaitsOnPerson, waitingRunWorksOn } from "../stores/projection";
import { isStatusAnswerRun } from "../workflows/status-answer-run";

export { isStatusAnswerRun, STATUS_ANSWER_DEFINITIONS } from "../workflows/status-answer-run";

export type OverviewApproval = PendingApproval & { projectId?: string; subThreadId?: string | null };

/**
 * What the Overview's status is read from, for one project: when this changes, the status
 * is asked again. A status check's own run is left out, so asking never makes it ask again.
 */
export function overviewStatusFingerprint(
  state: Pick<DaemonState, "workflowRuns" | "decisions" | "tasks" | "completions" | "subThreads" | "projects">,
  approvals: readonly OverviewApproval[],
  projectId: string,
): string {
  const parts: string[] = [];
  // A status check's sub-threads (classify, gather, reconcile, answer, fix-stale) are its own too.
  const statusRuns = new Set<string>();
  for (const r of Object.values(state.workflowRuns)) {
    if (isStatusAnswerRun(r)) {
      statusRuns.add(r.workflowId);
      continue;
    }
    if (r.projectId !== projectId) continue;
    const stages = Object.values(r.stages).map((st) => `${st.stageId}=${st.status}`).join(",");
    parts.push(`r|${r.workflowId}|${r.status}|${r.currentStageId ?? ""}|${stages}`);
  }
  for (const d of state.decisions) if (!d.projectId || d.projectId === projectId) parts.push(`d|${d.id}|${d.status}|${d.lawhStatus ?? ""}`);
  for (const t of state.tasks) if (!t.projectId || t.projectId === projectId) parts.push(`t|${t.id}|${t.status}`);
  for (const c of Object.values(state.completions)) if (!c.projectId || c.projectId === projectId) parts.push(`c|${c.id}|${c.verdict}|${c.closed ? 1 : 0}`);
  for (const s of state.subThreads) if (s.projectId === projectId && !(s.workflowId && statusRuns.has(s.workflowId))) parts.push(`s|${s.id}|${s.status}`);
  for (const a of approvals) if (!a.projectId || a.projectId === projectId) parts.push(`a|${a.turnId}|${a.requestId}`);
  const pr = state.projects.find((p) => p.id === projectId)?.pr;
  if (pr) parts.push(`p|${pr.number}|${pr.state}|${pr.checks}`);
  return parts.sort().join("\n");
}

export type WorkStatus =
  | "planned"
  | "in_progress"
  | "in_review"
  | "done"
  | "blocked"
  | "waiting_on_person";

export interface StatusMeta {
  status: WorkStatus;
  icon: IconName;
  labelKey:
    | "overview.status.planned"
    | "overview.status.inProgress"
    | "overview.status.inReview"
    | "overview.status.done"
    | "overview.status.blocked"
    | "overview.status.waitingOnPerson";
  /** Accessible foreground + tinted pill classes using theme tokens (light, dark, high-contrast). */
  badgeClass: string;
  /** Accessible solid fill class for tree progress bars and subway stations. */
  fillClass: string;
  /** CSS variable name for SVG strokes/fills (always uses theme tokens). */
  cssVar: string;
}

export const STATUS_META: Record<WorkStatus, StatusMeta> = {
  planned: {
    status: "planned",
    icon: "circleDashed",
    labelKey: "overview.status.planned",
    badgeClass: "border-border bg-surface-2 text-muted",
    fillClass: "bg-meter",
    cssVar: "var(--color-muted)",
  },
  in_progress: {
    status: "in_progress",
    icon: "play",
    labelKey: "overview.status.inProgress",
    badgeClass: "border-accent/50 bg-accent/15 text-accent",
    fillClass: "bg-accent",
    cssVar: "var(--color-accent)",
  },
  in_review: {
    status: "in_review",
    icon: "search",
    labelKey: "overview.status.inReview",
    badgeClass: "border-info/50 bg-info/15 text-info",
    fillClass: "bg-info",
    cssVar: "var(--color-info)",
  },
  done: {
    status: "done",
    icon: "checkCircle",
    labelKey: "overview.status.done",
    badgeClass: "border-ok/50 bg-ok/15 text-ok",
    fillClass: "bg-ok",
    cssVar: "var(--color-ok)",
  },
  blocked: {
    status: "blocked",
    icon: "alert",
    labelKey: "overview.status.blocked",
    badgeClass: "border-danger/50 bg-danger/15 text-danger",
    fillClass: "bg-danger",
    cssVar: "var(--color-danger)",
  },
  waiting_on_person: {
    status: "waiting_on_person",
    icon: "clock",
    labelKey: "overview.status.waitingOnPerson",
    badgeClass: "border-warn/50 bg-warn/15 text-warn",
    fillClass: "bg-warn",
    cssVar: "var(--color-warn)",
  },
};

export type SourceLinkKind = "decision" | "event" | "run" | "thread" | "pr" | "doc" | "inbox";

export interface SourceLink {
  kind: SourceLinkKind;
  label: string;
  id?: string | undefined;
  url?: string | undefined;
  /** The source's own link as status-answer read it (`tamma://workflow/<id>`, `https://…`). */
  link?: string | undefined;
}

export interface OverviewStatusLine {
  id: string;
  text: string;
  waitingOn?: string | undefined;
  source: SourceLink;
  stale?: boolean | undefined;
  staleNote?: string | undefined;
  /** For a stale flag: the live source that disagrees with it. */
  live?: ParsedLink | undefined;
}

export interface OverviewUserTask {
  id: string;
  title: string;
  status: WorkStatus;
  detail?: string | undefined;
  /** The other grouping's label: the role in the by-person view, the holder in the by-role view. */
  tag?: string | undefined;
  target: OverviewNodeTarget;
}

export interface OverviewUserGroup {
  id: string;
  actor: string;
  kind: "person" | "agent";
  tasks: OverviewUserTask[];
}

export type OverviewNodeTarget =
  | { kind: "doc"; docId: string; title: string; docType: "spec" | "design" | "plan"; body?: string | null }
  | { kind: "run"; workflowId: string; stageId?: string | null }
  | { kind: "thread"; threadId: string }
  | { kind: "decision"; decisionId: string }
  | { kind: "pr"; url: string; number: number }
  /** "Waiting on you" (tool approvals, start proposals). */
  | { kind: "inbox" }
  | { kind: "none" };

export interface StatusRollup {
  status: WorkStatus;
  total: number;
  done: number;
  inProgress: number;
  inReview: number;
  blocked: number;
  waitingOnPerson: number;
  planned: number;
  pct: number;
}

export interface OverviewTreeNode {
  id: string;
  kind: "project" | "epic" | "story" | "task";
  title: string;
  subtitle?: string | undefined;
  status: WorkStatus;
  rollup: StatusRollup;
  onActivePath: boolean;
  reason?: string | undefined;
  target: OverviewNodeTarget;
  children: OverviewTreeNode[];
}

export interface SubwayBranch {
  id: string;
  label: string;
  role: string;
  status: WorkStatus;
  reason?: string | undefined;
  /** Distinct theme-token CSS variable for this parallel branch track. */
  colorVar: string;
  /** Station index where this parallel work rejoins (fan-in); defaults to next main station. */
  rejoinIndex: number;
  target: OverviewNodeTarget;
}

export interface SubwayStation {
  id: string;
  title: string;
  detail?: string | undefined;
  status: WorkStatus;
  isCurrent: boolean;
  reason?: string | undefined;
  branches: SubwayBranch[];
  target: OverviewNodeTarget;
}

export interface OverviewSubwayMap {
  lineTitle: string;
  stations: SubwayStation[];
  currentIndex: number;
}

export type DocAcceptance = "accepted" | "in_review" | "draft" | "missing";

export interface OverviewDocItem {
  id: string;
  docType: "spec" | "design" | "plan";
  title: string;
  acceptance: DocAcceptance;
  summary: string;
  body: string | null;
  source: SourceLink;
  stale?: boolean;
}

export interface OverviewModel {
  project: Project | null;
  offlineNote: boolean;
  /** Current tasks grouped by who holds them: you, other people, Tamma's agents. */
  byUser: OverviewUserGroup[];
  /** The same tasks grouped by the role doing them. */
  byRole: OverviewUserGroup[];
  tree: OverviewTreeNode | null;
  subway: OverviewSubwayMap;
  docs: OverviewDocItem[];
}

const BRANCH_COLOR_VARS = [
  "var(--color-steer)",
  "var(--color-info)",
  "var(--color-accent)",
  "var(--color-warn)",
] as const;

export function rollupStatuses(statuses: readonly WorkStatus[], fallback: WorkStatus = "planned"): StatusRollup {
  if (statuses.length === 0) {
    return {
      status: fallback,
      total: 1,
      done: fallback === "done" ? 1 : 0,
      inProgress: fallback === "in_progress" ? 1 : 0,
      inReview: fallback === "in_review" ? 1 : 0,
      blocked: fallback === "blocked" ? 1 : 0,
      waitingOnPerson: fallback === "waiting_on_person" ? 1 : 0,
      planned: fallback === "planned" ? 1 : 0,
      pct: fallback === "done" ? 100 : 0,
    };
  }
  let done = 0;
  let inProgress = 0;
  let inReview = 0;
  let blocked = 0;
  let waitingOnPerson = 0;
  let planned = 0;
  for (const s of statuses) {
    if (s === "done") done++;
    else if (s === "in_progress") inProgress++;
    else if (s === "in_review") inReview++;
    else if (s === "blocked") blocked++;
    else if (s === "waiting_on_person") waitingOnPerson++;
    else planned++;
  }
  const total = statuses.length;
  let status: WorkStatus;
  if (done === total) status = "done";
  else if (blocked > 0) status = "blocked";
  else if (waitingOnPerson > 0) status = "waiting_on_person";
  else if (inProgress > 0) status = "in_progress";
  else if (inReview > 0) status = "in_review";
  else if (done > 0) status = "in_progress";
  else status = "planned";

  return {
    status,
    total,
    done,
    inProgress,
    inReview,
    blocked,
    waitingOnPerson,
    planned,
    pct: Math.round((done / total) * 100),
  };
}

function taskStatusToWorkStatus(status: TaskItem["status"]): WorkStatus {
  switch (status) {
    case "done":
      return "done";
    case "in_progress":
      return "in_progress";
    case "in_review":
      return "in_review";
    case "backlog":
    case "todo":
    default:
      return "planned";
  }
}

function stageStatusToWorkStatus(status: "running" | "waiting" | "error" | "done", stageTitle: string): WorkStatus {
  if (status === "done") return "done";
  if (status === "error") return "blocked";
  if (status === "waiting") return "waiting_on_person";
  if (/\breview\b/i.test(stageTitle)) return "in_review";
  return "in_progress";
}

/**
 * Whether a waiting run's current stage waits on you, as tammad decided it: its stage
 * sub-thread says `waiting` only when the person is needed (a question, a tool approval,
 * the Orchestrator asking them), and `running` while the run waits on its own coding run, the
 * Orchestrator or the machine (`waiting_on: "machine"`, a timed retry; `sub_thread_wait_status`). Live tool approvals are in
 * `subs` too (`daemon.projectSubThreads`). `null` when the run has no such sub-thread.
 */
function stageWaitsOnPerson(run: WorkflowRunState, subs: readonly SubThread[]): boolean | null {
  if (run.status !== "waiting" || !run.currentStageId) return null;
  const id = `${run.workflowId}:${run.currentStageId}`;
  const sub = subs.find((s) => s.id === id);
  if (!sub || sub.status === "done" || sub.status === "error") return null;
  return sub.status === "waiting";
}

function runStatusToWorkStatus(run: WorkflowRunState, subs: readonly SubThread[]): WorkStatus {
  if (run.status === "completed" || run.status === "dry_run_completed") return "done";
  if (run.status === "failed" || run.status === "rejected" || run.status === "cancelled" || run.codingStalled) {
    return "blocked";
  }
  // A flow wait only a restart ends is yours, though tammad says `running` on its stage.
  if (run.status === "escalated" || flowWaitsOnPerson(run)) return "waiting_on_person";
  // When the current stage has no live sub-thread (the run names no stage, or the stage's
  // sub-thread ended), the run's own flags say it: a waiting run waits on you unless it works on.
  if (stageWaitsOnPerson(run, subs) ?? (run.status === "waiting" && !waitingRunWorksOn(run))) {
    return "waiting_on_person";
  }
  const currentStage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
  if (currentStage && /\breview\b/i.test(currentStage.title || currentStage.stageId)) return "in_review";
  return "in_progress";
}

/** A run that is still moving (not finished, failed, cancelled or stalled). */
function runIsLive(run: WorkflowRunState): boolean {
  return (run.status === "running" || run.status === "waiting" || run.status === "escalated") && !run.codingStalled;
}

/**
 * Roll a run's stages up, letting the run's own state win when it is terminal or stuck:
 * a cancelled run whose current stage still says "running" is blocked, not in progress.
 */
function rollupRun(childStatuses: readonly WorkStatus[], runSt: WorkStatus): StatusRollup {
  const rollup = rollupStatuses(childStatuses, runSt);
  if (runSt === "blocked" || runSt === "waiting_on_person" || runSt === "done") rollup.status = runSt;
  return rollup;
}

/**
 * The current stage of a stuck run carries the run's state. A waiting stage waits on you only
 * when its run does (`runStatusToWorkStatus`): a run busy on its own coding run, held for the
 * Orchestrator or in a timed cloud retry works on.
 */
function stageWorkStatus(run: WorkflowRunState, stage: WorkflowRunState["stages"][string], subs: readonly SubThread[]): WorkStatus {
  const st = stageStatusToWorkStatus(stage.status, stage.title || stage.stageId);
  if (stage.stageId !== run.currentStageId || st === "done") return st;
  const runSt = runStatusToWorkStatus(run, subs);
  if (runSt === "done" && st === "in_progress") return "done";
  if (runSt === "blocked" || runSt === "waiting_on_person") return runSt;
  return st === "waiting_on_person" ? runSt : st;
}

export type OverviewTranslator = (key: MessageKey, params?: Params) => string;

const MAX_DONE_TASK_STATIONS = 4;
const MAX_PLANNED_TASK_STATIONS = 6;

function runWaitingReason(run: WorkflowRunState, subs: readonly SubThread[], t: OverviewTranslator): string | undefined {
  if (run.failure?.message) return run.failure.message;
  // Its `reason` is a code: the line said is the run line's, never the code.
  if (run.status === "waiting" && run.waitingForFlow) return t(flowWaitKey(run.waitingForFlow));
  if (run.reason) return run.reason;
  if (run.codingStalled) return t("overview.reason.stalledAt", { stage: run.codingStalled.step ?? run.codingStalled.kind });
  // A run that waits on no one (tammad's word, `stageWaitsOnPerson`) needs no reason.
  if (runStatusToWorkStatus(run, subs) !== "waiting_on_person") return undefined;
  if (run.codingAsks) return t("overview.reason.needsAnswer", { stage: run.codingAsks.step ?? run.codingAsks.kind });
  // Only a waiting or an escalated run waits on you.
  return t(run.status === "escalated" ? "overview.reason.escalated" : "overview.reason.waitingApproval");
}

export function formatDocumentBody(body: Record<string, unknown> | null | undefined): string | null {
  if (!body) return null;
  const direct = body["summary"] ?? body["markdown"] ?? body["content"] ?? body["text"];
  if (typeof direct === "string" && direct.trim()) return direct.trim();
  try {
    return JSON.stringify(body, null, 2);
  } catch {
    return null;
  }
}

export interface BuildOverviewInput {
  state: DaemonState;
  approvals: readonly OverviewApproval[];
  lawhEnabled: boolean;
  /** Live sub-threads (`daemon.projectSubThreads`: approval waits and live children applied). */
  subThreads?: readonly SubThread[];
  t?: OverviewTranslator;
}

export function buildOverviewModel({ state, approvals, lawhEnabled, subThreads, t = (k, p) => i18n.t(k, p) }: BuildOverviewInput): OverviewModel {
  const project =
    state.projects.find((p) => p.id === state.activeProjectId) ??
    state.projects.find((p) => !p.scratch) ??
    state.projects[0] ??
    null;

  const projectId = project?.id ?? null;
  const projectRuns = Object.values(state.workflowRuns)
    // A status check (`status-answer`) is how the Overview reads status, not work to show.
    .filter((r) => (!projectId || r.projectId === projectId) && !isStatusAnswerRun(r))
    // Newest first; ties break on the workflow id.
    .sort((a, b) => b.updatedAt - a.updatedAt || (b.workflowId > a.workflowId ? 1 : b.workflowId < a.workflowId ? -1 : 0));

  const projectTasks = state.tasks.filter((t) => !projectId || !t.projectId || t.projectId === projectId);
  const projectMilestones = state.milestones.filter((m) => !projectId || !m.projectId || m.projectId === projectId);
  const projectSubThreads = (subThreads ?? state.subThreads).filter((s) => !projectId || s.projectId === projectId);
  const projectApprovals = approvals.filter((a) => !projectId || !a.projectId || a.projectId === projectId);
  const projectDecisions = state.decisions.filter((d) => {
    if (projectId && d.projectId && d.projectId !== projectId) return false;
    // Hosted Lawh pages only appear when signed in with Lawh enabled; local workflow gates always show.
    if (!lawhEnabled && d.source !== "task" && !d.id.startsWith("task-")) return false;
    return true;
  });
  const projectCompletions: RunCompletionItem[] = Object.values(state.completions).filter(
    (c) => !projectId || !c.projectId || c.projectId === projectId,
  );

  const assigned = collectAssignedTasks({
    runs: projectRuns,
    tasks: projectTasks,
    subThreads: projectSubThreads,
    decisions: projectDecisions,
    approvals: projectApprovals,
    t,
  });
  const byUser = groupAssigned(assigned, "person");
  const byRole = groupAssigned(assigned, "role");

  const tree = project
    ? buildStatusTree({
        project,
        milestones: projectMilestones,
        tasks: projectTasks,
        runs: projectRuns,
        subThreads: projectSubThreads,
        decisions: projectDecisions,
        t,
      })
    : null;

  const subway = buildSubwayMap({
    project,
    runs: projectRuns,
    tasks: projectTasks,
    subThreads: projectSubThreads,
    t,
  });

  const docs = buildActiveDocs({
    runs: projectRuns,
    decisions: projectDecisions,
    completions: projectCompletions,
    t,
  });

  return {
    project,
    offlineNote: !lawhEnabled,
    byUser,
    byRole,
    tree,
    subway,
    docs,
  };
}

/** One current task, with who holds it (a person, or Tamma's agents) and the role doing it. */
interface AssignedTask {
  /** Where the task came from; the tracker's own duplicates are dropped by this, never by id. */
  source: "decision" | "approval" | "thread" | "run" | "tracker";
  task: OverviewUserTask;
  person: { id: string; label: string; kind: "person" | "agent" };
  role: { id: string; label: string; kind: "person" | "agent" };
}

/** One id per role however it is written: "UX Designer", "ux_designer" and "ux-designer" are one. */
function roleId(role: string): string {
  return role.trim().toLowerCase().replace(/[\s_-]+/g, "_");
}

/**
 * Roles a team often gives a shared human account ("Support", "DevOps", "SRE", "DBA"). A tracker
 * assignee by one of these names is a person, not Tamma's agent: putting a person's work under
 * Tamma is the worse mistake.
 */
const TEAM_ALIAS_ROLES: ReadonlySet<RoleId> = new Set(["support", "devops", "sre", "dba"]);

/** The canonical role a tracker assignee names when it is Tamma's agent; null for a person. */
function agentRoleOf(assignee: string): RoleId | null {
  const id = canonicalRoleOf(assignee);
  return id && !TEAM_ALIAS_ROLES.has(id) ? id : null;
}

function roleLabel(role: string, t: OverviewTranslator): string {
  const id = canonicalRoleOf(role);
  if (id) return t(roleNameKey(id));
  // An unknown role is shown as written the first time, with its first letter raised.
  const plain = role.trim().replace(/[_-]+/g, " ");
  return plain.charAt(0).toLocaleUpperCase() + plain.slice(1);
}

function collectAssignedTasks(args: {
  runs: WorkflowRunState[];
  tasks: TaskItem[];
  subThreads: SubThread[];
  decisions: LawhDecision[];
  approvals: OverviewApproval[];
  t: OverviewTranslator;
}): AssignedTask[] {
  const { t } = args;
  const you = { id: "person:you", label: t("overview.actor.you"), kind: "person" as const };
  const tamma = { id: "agent:tamma", label: t("overview.actor.tamma"), kind: "agent" as const };
  const approver = { id: "role:approver", label: t("overview.role.approver"), kind: "person" as const };
  const role = (name: string) => ({ id: `role:${canonicalRoleOf(name) ?? roleId(name)}`, label: roleLabel(name, t), kind: "agent" as const });
  const out: AssignedTask[] = [];

  // The person's waiting items first.
  for (const d of args.decisions.filter((x) => x.status === "pending")) {
    out.push({
      source: "decision",
      person: you,
      role: approver,
      task: {
        id: `u-dec-${d.id}`,
        title: d.title,
        status: "waiting_on_person",
        detail: d.source === "task" ? t("overview.reason.workflowGate") : t("overview.source.decision"),
        target: { kind: "decision", decisionId: d.id },
      },
    });
  }
  for (const a of args.approvals) {
    out.push({
      source: "approval",
      person: you,
      role: approver,
      task: {
        id: `u-appr-${a.turnId}-${a.requestId}`,
        title: a.summary || a.toolName,
        status: "waiting_on_person",
        detail: t("overview.reason.approvalRequested"),
        target: { kind: "inbox" },
      },
    });
  }

  // Active sub-threads: Tamma's agents, each in its role.
  for (const sub of args.subThreads) {
    if (sub.status === "done") continue;
    const name = sub.agent || t("overview.actor.agent");
    const status: WorkStatus =
      sub.status === "error"
        ? "blocked"
        : sub.status === "waiting"
          ? "waiting_on_person"
          : /\breview/i.test(name) || /\breview/i.test(sub.title)
            ? "in_review"
            : "in_progress";
    out.push({
      source: "thread",
      person: tamma,
      role: role(name),
      task: { id: `u-sub-${sub.id}`, title: sub.title, status, detail: sub.failure?.message, target: { kind: "thread", threadId: sub.id } },
    });
  }

  // Active workflow runs without sub-threads belong to Tamma's Orchestrator, or to the person they wait on.
  for (const run of args.runs) {
    const wStatus = runStatusToWorkStatus(run, args.subThreads);
    if (wStatus === "done") continue;
    const hasSub = args.subThreads.some((s) => s.workflowId === run.workflowId && s.status !== "done");
    if (hasSub) continue;
    const stage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
    const isPerson = wStatus === "waiting_on_person";
    out.push({
      source: "run",
      person: isPerson ? you : tamma,
      role: isPerson ? approver : role("orchestrator"),
      task: {
        id: `u-run-${run.workflowId}`,
        title: stage ? `${run.issueId || t("overview.source.run")} · ${stage.title || stage.stageId}` : (run.issueId || t("overview.source.run")),
        status: wStatus,
        detail: runWaitingReason(run, args.subThreads, t),
        target: { kind: "run", workflowId: run.workflowId, stageId: run.currentStageId },
      },
    });
  }

  // Active tracker tasks: an assignee named for a role ("Developer", or a former name like
  // "Writer") is Tamma's agent in that role, unless the role is a team's shared alias; anyone
  // else is a person on the team.
  for (const task of args.tasks) {
    if (task.status === "done" || task.status === "todo" || task.status === "backlog") continue;
    const assignee = task.assignee?.trim() ?? "";
    const assigneeRole = agentRoleOf(assignee);
    let person: AssignedTask["person"];
    let taskRole: AssignedTask["role"];
    if (assignee.toLowerCase() === "you") {
      person = you;
      taskRole = { id: "role:assignee", label: t("overview.role.assignee"), kind: "person" };
    } else if (assigneeRole) {
      person = tamma;
      taskRole = role(assigneeRole);
    } else if (assignee) {
      person = { id: `person:${assignee.toLowerCase()}`, label: assignee, kind: "person" };
      taskRole = { id: "role:assignee", label: t("overview.role.assignee"), kind: "person" };
    } else {
      person = { id: "person:unassigned", label: t("overview.actor.unassigned"), kind: "person" };
      taskRole = { id: "role:unassigned", label: t("overview.actor.unassigned"), kind: "person" };
    }
    // The tracker may list one task twice (two boards): one row per holder. A thread or run of
    // the same title is other work and stays.
    if (out.some((x) => x.source === "tracker" && x.person.id === person.id && x.task.title === task.title)) continue;
    out.push({
      source: "tracker",
      person,
      role: taskRole,
      task: {
        id: `u-task-${task.id}`,
        title: task.title,
        status: taskStatusToWorkStatus(task.status),
        target: task.url ? { kind: "pr", url: task.url, number: 0 } : { kind: "none" },
      },
    });
  }
  return out;
}

/** Groups the current tasks by who holds them, or by the role doing them. People come first. */
function groupAssigned(items: readonly AssignedTask[], by: "person" | "role"): OverviewUserGroup[] {
  const groups = new Map<string, OverviewUserGroup>();
  for (const item of items) {
    const key = by === "person" ? item.person : item.role;
    let g = groups.get(key.id);
    if (!g) {
      g = { id: key.id, actor: key.label, kind: key.kind, tasks: [] };
      groups.set(key.id, g);
    }
    g.tasks.push({ ...item.task, tag: by === "person" ? item.role.label : item.person.label });
  }
  return Array.from(groups.values()).sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "person" ? -1 : 1;
    if (a.id === "person:you") return -1;
    if (b.id === "person:you") return 1;
    return a.actor.localeCompare(b.actor);
  });
}

function buildStatusTree(args: {
  project: Project;
  milestones: Milestone[];
  tasks: TaskItem[];
  runs: WorkflowRunState[];
  subThreads: SubThread[];
  decisions: LawhDecision[];
  t: OverviewTranslator;
}): OverviewTreeNode {
  const { t } = args;
  const bodyByDocId = new Map<string, { body: string | null; docType: "spec" | "design" | "plan" }>();
  for (const d of args.decisions) {
    if (d.documentId) {
      bodyByDocId.set(d.documentId, {
        body: formatDocumentBody(d.documentBody) ?? (d.summary || null),
        docType: classifyDocType(d.documentType ?? d.subjectKind, d.title) ?? "plan",
      });
    }
  }

  const stageTarget = (run: WorkflowRunState, stage: WorkflowRunState["stages"][string]): OverviewNodeTarget => {
    if (stage.documentId) {
      const matched = bodyByDocId.get(stage.documentId);
      const docType = matched?.docType ?? classifyDocType(stage.stageId, stage.title) ?? "plan";
      return {
        kind: "doc",
        docId: stage.documentId,
        title: stage.title || stage.stageId,
        docType,
        body: matched?.body ?? null,
      };
    }
    return { kind: "run", workflowId: run.workflowId, stageId: stage.stageId };
  };

  const epicNodes: OverviewTreeNode[] = [];

  // 1. Milestones as Epics -> their Tasks as Stories/Tasks.
  const usedTaskIds = new Set<string>();
  for (const ms of args.milestones) {
    const msTasks = args.tasks.filter((task) => task.milestoneId === ms.id);
    const storyNodes: OverviewTreeNode[] = msTasks.map((task) => {
      usedTaskIds.add(task.id);
      const st = taskStatusToWorkStatus(task.status);
      // `args.runs` is newest first, so this is the run that currently stands for the task.
      const matchingRun = args.runs.find((r) => r.issueId === task.id);
      const taskChildren: OverviewTreeNode[] = matchingRun
        ? Object.values(matchingRun.stages).map((stage) => {
            const stageSt = stageWorkStatus(matchingRun, stage, args.subThreads);
            return {
              id: `stage:${matchingRun.workflowId}:${stage.stageId}`,
              kind: "task",
              title: stage.title || stage.stageId,
              status: stageSt,
              rollup: rollupStatuses([], stageSt),
              onActivePath: matchingRun.currentStageId === stage.stageId && runIsLive(matchingRun),
              reason: stage.failure?.message,
              target: stageTarget(matchingRun, stage),
              children: [],
            };
          })
        : [];
      // A story the tracker marks done stays done whatever its last run did.
      const rollup = matchingRun && st !== "done"
        ? rollupRun(taskChildren.map((c) => c.status), runStatusToWorkStatus(matchingRun, args.subThreads))
        : rollupStatuses([], st);
      const onActivePath =
        rollup.status === "in_progress" ||
        rollup.status === "in_review" ||
        rollup.status === "waiting_on_person" ||
        taskChildren.some((c) => c.onActivePath);
      return {
        id: `story:${task.id}`,
        kind: "story",
        title: task.title,
        subtitle: task.assignee ?? undefined,
        status: rollup.status,
        rollup,
        onActivePath,
        target: matchingRun
          ? { kind: "run", workflowId: matchingRun.workflowId, stageId: matchingRun.currentStageId }
          : { kind: "none" },
        children: taskChildren,
      };
    });

    const fallback: WorkStatus = ms.progress >= 1 ? "done" : ms.progress > 0 ? "in_progress" : "planned";
    const rollup = storyNodes.length
      ? rollupStatuses(storyNodes.map((s) => s.status), fallback)
      : {
          ...rollupStatuses([], fallback),
          pct: Math.round(Math.max(0, Math.min(1, ms.progress)) * 100),
        };
    epicNodes.push({
      id: `epic:${ms.id}`,
      kind: "epic",
      title: ms.name,
      subtitle: ms.targetDate ? t("overview.tree.targetDate", { date: ms.targetDate }) : undefined,
      status: rollup.status,
      rollup,
      onActivePath: storyNodes.some((s) => s.onActivePath) || rollup.status === "in_progress",
      target: storyNodes[0]?.target ?? { kind: "none" },
      children: storyNodes,
    });
  }

  // 2. Runs not linked to a milestone task appear under a "Runs" group.
  const unlinkedRuns = args.runs.filter((r) => !r.issueId || !usedTaskIds.has(r.issueId));
  if (unlinkedRuns.length > 0) {
    const runStories: OverviewTreeNode[] = unlinkedRuns.map((run) => {
      const stages = Object.values(run.stages);
      const stageNodes: OverviewTreeNode[] = stages.map((stage) => {
        const st = stageWorkStatus(run, stage, args.subThreads);
        return {
          id: `stage:${run.workflowId}:${stage.stageId}`,
          kind: "task",
          title: stage.title || stage.stageId,
          status: st,
          rollup: rollupStatuses([], st),
          onActivePath: run.currentStageId === stage.stageId && runIsLive(run),
          reason: stage.failure?.message,
          target: stageTarget(run, stage),
          children: [],
        };
      });
      const linkedSubs = args.subThreads.filter((s) => s.workflowId === run.workflowId);
      for (const sub of linkedSubs) {
        if (stageNodes.some((n) => n.title === sub.title)) continue;
        const st = stageStatusToWorkStatus(sub.status, sub.title);
        stageNodes.push({
          id: `sub:${sub.id}`,
          kind: "task",
          title: `${sub.agent}: ${sub.title}`,
          status: st,
          rollup: rollupStatuses([], st),
          onActivePath: sub.status === "running" || sub.status === "waiting",
          reason: sub.failure?.message,
          target: { kind: "thread", threadId: sub.id },
          children: [],
        });
      }
      const runSt = runStatusToWorkStatus(run, args.subThreads);
      const rollup = rollupRun(stageNodes.map((n) => n.status), runSt);
      return {
        id: `run:${run.workflowId}`,
        kind: "story",
        title: run.issueId || run.definitionId || t("overview.source.run"),
        subtitle: run.source === "tamma_ai" ? "Tamma AI" : undefined,
        status: rollup.status,
        rollup,
        onActivePath: runSt === "in_progress" || runSt === "in_review" || runSt === "waiting_on_person",
        reason: runWaitingReason(run, args.subThreads, t),
        target: { kind: "run", workflowId: run.workflowId, stageId: run.currentStageId },
        children: stageNodes,
      };
    });
    const rollup = rollupStatuses(runStories.map((s) => s.status), "in_progress");
    epicNodes.push({
      id: "epic:workflows",
      kind: "epic",
      title: t("overview.tree.runs"),
      status: rollup.status,
      rollup,
      onActivePath: runStories.some((s) => s.onActivePath),
      target: runStories[0]?.target ?? { kind: "none" },
      children: runStories,
    });
  }

  // 3. Remaining ungrouped tracker tasks.
  const remainingTasks = args.tasks.filter((task) => !usedTaskIds.has(task.id));
  if (remainingTasks.length > 0) {
    const taskNodes: OverviewTreeNode[] = remainingTasks.map((task) => {
      const st = taskStatusToWorkStatus(task.status);
      return {
        id: `task:${task.id}`,
        kind: "task",
        title: task.title,
        subtitle: task.assignee ?? undefined,
        status: st,
        rollup: rollupStatuses([], st),
        onActivePath: st === "in_progress" || st === "in_review",
        target: { kind: "none" },
        children: [],
      };
    });
    const rollup = rollupStatuses(taskNodes.map((n) => n.status), "planned");
    epicNodes.push({
      id: "epic:backlog",
      kind: "epic",
      title: t("overview.tree.tasks"),
      status: rollup.status,
      rollup,
      onActivePath: taskNodes.some((n) => n.onActivePath),
      target: { kind: "none" },
      children: taskNodes,
    });
  }

  const projectFallback: WorkStatus =
    args.project.status === "waiting_decision"
      ? "waiting_on_person"
      : args.project.status === "running"
        ? "in_progress"
        : args.project.completed
          ? "done"
          : "planned";
  const projectRollup = epicNodes.length
    ? rollupStatuses(epicNodes.map((e) => e.status), projectFallback)
    : rollupStatuses([], projectFallback);
  const pendingDecision = args.decisions.find((d) => d.status === "pending");
  // A pending decision means the project waits on a person, whatever its epics say.
  if (pendingDecision && projectRollup.status !== "blocked") projectRollup.status = "waiting_on_person";

  return {
    id: `project:${args.project.id}`,
    kind: "project",
    title: args.project.name,
    subtitle: args.project.branch ?? undefined,
    status: projectRollup.status,
    rollup: projectRollup,
    onActivePath: epicNodes.some((e) => e.onActivePath),
    target: pendingDecision ? { kind: "decision", decisionId: pendingDecision.id } : { kind: "none" },
    children: epicNodes,
  };
}

function buildSubwayMap(args: {
  project: Project | null;
  runs: WorkflowRunState[];
  tasks: TaskItem[];
  subThreads: SubThread[];
  t: OverviewTranslator;
}): OverviewSubwayMap {
  const { t } = args;
  const activeRun =
    args.runs.find((r) => r.status === "running" || r.status === "waiting" || r.status === "escalated") ??
    args.runs[0] ??
    null;

  const stations: SubwayStation[] = [];
  let lineTitle = args.project?.name ?? t("overview.queue.heading");

  // 1. Completed tracker tasks sit BEHIND "You are here" (capped to keep the map compact).
  const doneTasks = args.tasks
    .filter((task) => task.status === "done" && task.id !== activeRun?.issueId)
    .slice(-MAX_DONE_TASK_STATIONS);
  for (const task of doneTasks) {
    stations.push({
      id: `st:task:${task.id}`,
      title: task.title,
      detail: task.assignee ?? undefined,
      status: "done",
      isCurrent: false,
      branches: [],
      target: { kind: "none" },
    });
  }

  // 2. Active run's stages come next (with only active parallel sub-threads branching off).
  if (activeRun) {
    lineTitle = activeRun.issueId || activeRun.definitionId || t("overview.source.run");
    const stages = Object.values(activeRun.stages);
    const baseOffset = stations.length;
    const runSubs = args.subThreads.filter(
      (s) => s.status !== "done" && (s.workflowId === activeRun.workflowId || (!s.workflowId && activeRun.status === "running")),
    );
    for (let i = 0; i < stages.length; i++) {
      const stage = stages[i]!;
      const st = stageWorkStatus(activeRun, stage, args.subThreads);
      const isCurrent =
        activeRun.currentStageId === stage.stageId &&
        activeRun.status !== "completed" &&
        activeRun.status !== "dry_run_completed";
      const branches: SubwayBranch[] = isCurrent
        ? runSubs
            .filter((sub) => sub.title !== stage.title)
            .slice(0, 4)
            .map((sub, bIdx) => ({
              id: `br-${sub.id}`,
              label: sub.title,
              role: sub.agent || t("overview.actor.agent"),
              status: stageStatusToWorkStatus(sub.status, sub.title),
              reason: sub.failure?.message ?? (sub.status === "waiting" ? t("overview.reason.waitingInput") : undefined),
              colorVar: BRANCH_COLOR_VARS[bIdx % BRANCH_COLOR_VARS.length]!,
              rejoinIndex: baseOffset + Math.min(i + 1, Math.max(stages.length - 1, i)),
              target: { kind: "thread", threadId: sub.id },
            }))
        : [];
      stations.push({
        id: `st:${activeRun.workflowId}:${stage.stageId}`,
        title: stage.title || stage.stageId,
        status: st,
        isCurrent,
        reason: stage.failure?.message ?? (isCurrent ? runWaitingReason(activeRun, args.subThreads, t) : undefined),
        branches,
        target: { kind: "run", workflowId: activeRun.workflowId, stageId: stage.stageId },
      });
    }
  }

  // 3. Remaining active (when no run covers them) + upcoming planned tracker tasks (capped).
  const upcomingTasks = args.tasks
    .filter((task) => task.status !== "done" && task.id !== activeRun?.issueId)
    .sort((a, b) => {
      const rank = (s: TaskItem["status"]): number => (s === "in_progress" || s === "in_review" ? 0 : 1);
      return rank(a.status) - rank(b.status);
    })
    .slice(0, MAX_PLANNED_TASK_STATIONS);
  for (const task of upcomingTasks) {
    if (stations.some((s) => s.title === task.title)) continue;
    const st = taskStatusToWorkStatus(task.status);
    stations.push({
      id: `st:task:${task.id}`,
      title: task.title,
      detail: task.assignee ?? undefined,
      status: st,
      isCurrent: false,
      branches: [],
      target: { kind: "none" },
    });
  }

  // Ensure parallel standalone sub-threads show as branches off the current station even when no run stages exist.
  let currentIndex = stations.findIndex((s) => s.isCurrent);
  if (currentIndex < 0) {
    currentIndex = stations.findIndex(
      (s) => s.status === "in_progress" || s.status === "in_review" || s.status === "waiting_on_person" || s.status === "blocked",
    );
    if (currentIndex >= 0) stations[currentIndex]!.isCurrent = true;
  }
  if (currentIndex >= 0 && stations[currentIndex]!.branches.length === 0) {
    const current = stations[currentIndex]!;
    // Only this line's own parallel work: the active run's sub-threads (or unattached ones when
    // there is no run), never the current station's own thread and never other runs' threads.
    const parallelSubs = args.subThreads
      .filter((s) => s.status !== "done" && s.title !== current.title)
      .filter((s) => (activeRun ? s.workflowId === activeRun.workflowId : !s.workflowId))
      .slice(0, 3);
    if (parallelSubs.length > 0) {
      stations[currentIndex]!.branches = parallelSubs.map((sub, bIdx) => ({
        id: `br-${sub.id}`,
        label: sub.title,
        role: sub.agent || t("overview.actor.agent"),
        status: stageStatusToWorkStatus(sub.status, sub.title),
        reason: sub.failure?.message ?? (sub.status === "waiting" ? t("overview.reason.waitingInput") : undefined),
        colorVar: BRANCH_COLOR_VARS[bIdx % BRANCH_COLOR_VARS.length]!,
        rejoinIndex: Math.min(currentIndex + 1, stations.length - 1),
        target: { kind: "thread", threadId: sub.id },
      }));
    }
  }

  for (let i = 0; i < stations.length; i++) {
    for (const br of stations[i]!.branches) {
      if (br.rejoinIndex <= i && i < stations.length - 1) br.rejoinIndex = i + 1;
    }
  }

  return { lineTitle, stations, currentIndex };
}

export function classifyDocType(raw: string | null | undefined, title: string): "spec" | "design" | "plan" | null {
  const probe = `${raw ?? ""} ${title}`.toLowerCase();
  if (/\b(spec|specification|requirement|requirements)\b/.test(probe)) return "spec";
  if (/\b(design|ux|architecture)\b/.test(probe)) return "design";
  if (/\b(plan|brief|test[-_ ]?plan)\b/.test(probe)) return "plan";
  return null;
}

function buildActiveDocs(args: {
  runs: WorkflowRunState[];
  decisions: LawhDecision[];
  completions: RunCompletionItem[];
  t: OverviewTranslator;
}): OverviewDocItem[] {
  const { t } = args;
  const byType = new Map<"spec" | "design" | "plan", OverviewDocItem>();

  for (const d of args.decisions) {
    const docType = classifyDocType(d.documentType ?? d.subjectKind, d.title);
    if (!docType) continue;
    const acceptance: DocAcceptance =
      d.status === "decided" ? "accepted" : d.severity === "always_escalate" || d.status === "pending" ? "in_review" : "draft";
    if (!byType.has(docType)) {
      byType.set(docType, {
        id: d.documentId ?? `doc-${d.id}`,
        docType,
        title: d.title,
        acceptance,
        summary: d.summary || d.title,
        body: formatDocumentBody(d.documentBody),
        source: { kind: "decision", label: t("overview.source.decision"), id: d.id, url: d.url || undefined },
        stale: d.lawhStatus === "stale",
      });
    }
  }

  for (const run of args.runs) {
    for (const stage of Object.values(run.stages)) {
      if (!stage.documentId) continue;
      const docType = classifyDocType(stage.stageId, stage.title);
      if (!docType || byType.has(docType)) continue;
      const runLabel = run.issueId || run.definitionId || t("overview.source.run");
      byType.set(docType, {
        id: stage.documentId,
        docType,
        title: stage.title || runLabel,
        acceptance: stage.status === "done" ? "accepted" : stage.status === "waiting" ? "in_review" : "draft",
        summary: t("overview.reason.producedBy", { run: runLabel }),
        body: null,
        source: { kind: "doc", label: t("overview.source.doc"), id: stage.documentId },
      });
    }
  }

  const order: ("spec" | "design" | "plan")[] = ["spec", "design", "plan"];
  return order.flatMap((tKey) => {
    const existing = byType.get(tKey);
    return existing ? [existing] : [];
  });
}
