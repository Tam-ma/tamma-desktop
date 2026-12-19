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
import type { DaemonState } from "../stores/reducer";
import type { PendingApproval } from "../usage/provider-setup";

export type OverviewApproval = PendingApproval & { projectId?: string; subThreadId?: string | null };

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
}

export interface OverviewStatusLine {
  id: string;
  text: string;
  waitingOn?: string | undefined;
  source: SourceLink;
  stale?: boolean | undefined;
  staleNote?: string | undefined;
}

export interface OverviewStatusSummary {
  done: OverviewStatusLine[];
  waiting: OverviewStatusLine[];
  next: OverviewStatusLine[];
  staleFlags: OverviewStatusLine[];
}

export interface OverviewUserTask {
  id: string;
  title: string;
  status: WorkStatus;
  detail?: string | undefined;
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
  status: OverviewStatusSummary;
  byUser: OverviewUserGroup[];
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

function runStatusToWorkStatus(run: WorkflowRunState): WorkStatus {
  if (run.status === "completed" || run.status === "dry_run_completed") return "done";
  if (run.status === "failed" || run.status === "rejected" || run.status === "cancelled" || run.codingStalled) {
    return "blocked";
  }
  if (run.status === "escalated" || run.codingAsks || (run.status === "waiting" && !run.codingWait && !run.heldForOrchestrator)) {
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

/** The current stage of a stuck run carries the run's state. */
function stageWorkStatus(run: WorkflowRunState, stage: WorkflowRunState["stages"][string]): WorkStatus {
  const st = stageStatusToWorkStatus(stage.status, stage.title || stage.stageId);
  if (stage.stageId !== run.currentStageId || st === "done") return st;
  const runSt = runStatusToWorkStatus(run);
  if (runSt === "done" && st === "in_progress") return "done";
  return runSt === "blocked" || runSt === "waiting_on_person" ? runSt : st;
}

/** The most recently updated run for the same issue (or the run itself when it has none). */
function newestRunFor(runs: readonly WorkflowRunState[], run: WorkflowRunState): WorkflowRunState {
  if (!run.issueId) return run;
  // Ties break on the workflow id, so exactly one run per issue counts as newest.
  const newer = (a: WorkflowRunState, b: WorkflowRunState): boolean =>
    b.updatedAt > a.updatedAt || (b.updatedAt === a.updatedAt && b.workflowId > a.workflowId);
  return runs.filter((r) => r.issueId === run.issueId).reduce((a, b) => (newer(a, b) ? b : a), run);
}

export type OverviewTranslator = (key: MessageKey, params?: Params) => string;

const MAX_DONE_TASK_STATIONS = 4;
const MAX_PLANNED_TASK_STATIONS = 6;

function runWaitingReason(run: WorkflowRunState, t: OverviewTranslator): string | undefined {
  if (run.failure?.message) return run.failure.message;
  if (run.reason) return run.reason;
  if (run.codingStalled) return t("overview.reason.stalledAt", { stage: run.codingStalled.step ?? run.codingStalled.kind });
  if (run.codingAsks) return t("overview.reason.needsAnswer", { stage: run.codingAsks.step ?? run.codingAsks.kind });
  if (run.waitingForLimits) return t("overview.reason.waitingApproval");
  if (run.status === "waiting") return t("overview.reason.waitingApproval");
  if (run.status === "escalated") return t("overview.reason.escalated");
  return undefined;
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
    .filter((r) => !projectId || r.projectId === projectId)
    // Newest first; ties break on the workflow id, the same order `newestRunFor` uses.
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
  const projectThreadItems: OrcItem[] = projectId ? (state.threads[projectId] ?? []) : [];

  const status = buildStatusSummary({
    project,
    runs: projectRuns,
    tasks: projectTasks,
    decisions: projectDecisions,
    approvals: projectApprovals,
    completions: projectCompletions,
    threadItems: projectThreadItems,
    t,
  });

  const byUser = buildUserGroups({
    runs: projectRuns,
    tasks: projectTasks,
    subThreads: projectSubThreads,
    decisions: projectDecisions,
    approvals: projectApprovals,
    t,
  });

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
    status,
    byUser,
    tree,
    subway,
    docs,
  };
}

function buildStatusSummary(args: {
  project: Project | null;
  runs: WorkflowRunState[];
  tasks: TaskItem[];
  decisions: LawhDecision[];
  approvals: OverviewApproval[];
  completions: RunCompletionItem[];
  threadItems: OrcItem[];
  t: OverviewTranslator;
}): OverviewStatusSummary {
  const { t } = args;
  const done: OverviewStatusLine[] = [];
  const waiting: OverviewStatusLine[] = [];
  const next: OverviewStatusLine[] = [];
  const staleFlags: OverviewStatusLine[] = [];
  const youLabel = t("overview.actor.you");

  // 1. Live decisions (decided -> done; pending -> waiting on you; stale -> flagged).
  for (const d of args.decisions) {
    if (d.lawhStatus === "stale") {
      staleFlags.push({
        id: `stale-dec-${d.id}`,
        text: d.title,
        stale: true,
        staleNote: t("overview.reason.stale"),
        source: { kind: "decision", label: t("overview.source.decision"), id: d.id, url: d.url || undefined },
      });
    }
    if (d.status === "decided") {
      const choice = d.options.find((o) => o.id === d.lockedOption)?.label ?? d.lockedOption ?? t("overview.reason.decided");
      done.push({
        id: `done-dec-${d.id}`,
        text: `${d.title}: ${choice}`,
        source: { kind: "decision", label: t("overview.source.decision"), id: d.id, url: d.url || undefined },
      });
    } else {
      waiting.push({
        id: `wait-dec-${d.id}`,
        text: d.title,
        waitingOn: youLabel,
        source: {
          kind: "decision",
          label: d.source === "task" ? t("overview.source.taskGate") : t("overview.source.decision"),
          id: d.id,
          url: d.url || undefined,
        },
      });
    }
  }

  // 2. Pending tool/action approvals.
  for (const a of args.approvals) {
    waiting.push({
      id: `wait-appr-${a.turnId}-${a.requestId}`,
      text: a.summary || a.toolName,
      waitingOn: youLabel,
      source: { kind: "inbox", label: t("overview.source.approval"), id: a.requestId },
    });
  }

  // 3. Workflow runs (done, waiting, active/next).
  for (const run of args.runs) {
    const label = run.issueId || run.definitionId || t("overview.source.run");
    const wStatus = runStatusToWorkStatus(run);
    if (wStatus === "done") {
      done.push({
        id: `done-run-${run.workflowId}`,
        text: t("overview.reason.runCompleted", { label }),
        source: { kind: "run", label: t("overview.source.run"), id: run.workflowId },
      });
    } else if (
      run.status === "cancelled" ||
      (wStatus === "blocked" && !runIsLive(run) && !run.codingStalled && run !== newestRunFor(args.runs, run))
    ) {
      // A cancelled run, or an older failed run that a newer run of the same work replaced,
      // is history: it waits on nobody.
      continue;
    } else if (wStatus === "waiting_on_person" || wStatus === "blocked") {
      const reason = runWaitingReason(run, t) ?? t(STATUS_META[wStatus].labelKey);
      waiting.push({
        id: `wait-run-${run.workflowId}`,
        text: t("overview.reason.runWaiting", { label, reason }),
        waitingOn: wStatus === "waiting_on_person" ? youLabel : undefined,
        source: { kind: "run", label: t("overview.source.run"), id: run.workflowId },
      });
    } else {
      const stage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
      next.push({
        id: `next-run-${run.workflowId}`,
        text: stage
          ? t("overview.reason.runStage", { label, stage: stage.title || stage.stageId })
          : t("overview.reason.runStage", { label, stage: t("overview.status.inProgress") }),
        source: { kind: "run", label: t("overview.source.run"), id: run.workflowId },
      });
    }
  }

  // 4. Completions & explicit next steps.
  for (const comp of args.completions) {
    if (comp.verdict === "all_done" || comp.verdict === "ready_to_merge") {
      done.push({
        id: `done-comp-${comp.id}`,
        text: comp.summary || t("overview.status.done"),
        source: { kind: "run", label: t("overview.source.completion"), id: comp.workflowId },
      });
    }
    if (comp.nextStep && !comp.closed) {
      next.push({
        id: `next-comp-${comp.id}`,
        text: comp.nextStep.label,
        source: { kind: "run", label: t("overview.source.run"), id: comp.workflowId },
      });
    }
  }

  // 5. PR status & stale-PR check.
  if (args.project?.pr) {
    const pr = args.project.pr;
    const prLabel = t("overview.source.pr", { number: pr.number });
    if (pr.state === "merged") {
      done.push({
        id: `done-pr-${pr.number}`,
        text: t("overview.reason.runCompleted", { label: prLabel }),
        source: { kind: "pr", label: prLabel, url: pr.url },
      });
    } else if (pr.checks === "failing") {
      waiting.push({
        id: `wait-pr-${pr.number}`,
        text: t("overview.reason.prChecksFailing", { number: pr.number }),
        waitingOn: t("overview.actor.ci"),
        source: { kind: "pr", label: prLabel, url: pr.url },
      });
    } else {
      next.push({
        id: `next-pr-${pr.number}`,
        text: t("overview.reason.prSummary", { number: pr.number, state: t("overview.status.inReview") }),
        source: { kind: "pr", label: prLabel, url: pr.url },
      });
    }
  }

  // 6. Pending start proposals in the thread.
  for (const item of args.threadItems) {
    if (item.kind === "activity" && item.proposalId) {
      waiting.push({
        id: `wait-prop-${item.proposalId}`,
        text: item.label,
        waitingOn: youLabel,
        source: { kind: "inbox", label: t("overview.source.startApproval"), id: item.proposalId },
      });
    }
  }

  // 7. Queued / done tracker tasks if no runs filled them yet.
  for (const task of args.tasks) {
    if (task.status === "done" && done.length < 6) {
      done.push({
        id: `done-task-${task.id}`,
        text: task.title,
        source: { kind: "event", label: task.id || t("overview.source.task"), url: task.url || undefined },
      });
    } else if ((task.status === "todo" || task.status === "backlog") && next.length < 6) {
      next.push({
        id: `next-task-${task.id}`,
        text: task.title,
        source: { kind: "event", label: task.id || t("overview.source.task"), url: task.url || undefined },
      });
    }
  }

  return {
    done: done.slice(0, 6),
    waiting: waiting.slice(0, 6),
    next: next.slice(0, 6),
    staleFlags: staleFlags.slice(0, 4),
  };
}

function buildUserGroups(args: {
  runs: WorkflowRunState[];
  tasks: TaskItem[];
  subThreads: SubThread[];
  decisions: LawhDecision[];
  approvals: OverviewApproval[];
  t: OverviewTranslator;
}): OverviewUserGroup[] {
  const { t } = args;
  const youLabel = t("overview.actor.you");
  const tammaLabel = t("overview.actor.tamma");
  const unassignedLabel = t("overview.actor.unassigned");
  const groups = new Map<string, OverviewUserGroup>();
  const ensure = (id: string, actor: string, kind: "person" | "agent"): OverviewUserGroup => {
    let g = groups.get(id);
    if (!g) {
      g = { id, actor, kind, tasks: [] };
      groups.set(id, g);
    }
    return g;
  };

  // Person's waiting items first.
  for (const d of args.decisions.filter((x) => x.status === "pending")) {
    ensure("person:you", youLabel, "person").tasks.push({
      id: `u-dec-${d.id}`,
      title: d.title,
      status: "waiting_on_person",
      detail: d.source === "task" ? t("overview.reason.workflowGate") : t("overview.source.decision"),
      target: { kind: "decision", decisionId: d.id },
    });
  }
  for (const a of args.approvals) {
    ensure("person:you", youLabel, "person").tasks.push({
      id: `u-appr-${a.turnId}-${a.requestId}`,
      title: a.summary || a.toolName,
      status: "waiting_on_person",
      detail: t("overview.reason.approvalRequested"),
      target: { kind: "inbox" },
    });
  }

  // Active sub-threads grouped by agent/role.
  for (const sub of args.subThreads) {
    if (sub.status === "done") continue;
    const role = sub.agent || t("overview.actor.agent");
    const status: WorkStatus =
      sub.status === "error"
        ? "blocked"
        : sub.status === "waiting"
          ? "waiting_on_person"
          : /\breview/i.test(role) || /\breview/i.test(sub.title)
            ? "in_review"
            : "in_progress";
    ensure(`agent:${role.toLowerCase()}`, role, "agent").tasks.push({
      id: `u-sub-${sub.id}`,
      title: sub.title,
      status,
      detail: sub.failure?.message,
      target: { kind: "thread", threadId: sub.id },
    });
  }

  // Active workflow runs without sub-threads belong to Tamma or the person waiting.
  for (const run of args.runs) {
    const wStatus = runStatusToWorkStatus(run);
    if (wStatus === "done") continue;
    const hasSub = args.subThreads.some((s) => s.workflowId === run.workflowId && s.status !== "done");
    if (hasSub) continue;
    const stage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
    const isPerson = wStatus === "waiting_on_person";
    const actor = isPerson ? youLabel : tammaLabel;
    const kind = isPerson ? "person" : "agent";
    ensure(isPerson ? "person:you" : "agent:tamma", actor, kind).tasks.push({
      id: `u-run-${run.workflowId}`,
      title: stage ? `${run.issueId || t("overview.source.run")} · ${stage.title || stage.stageId}` : (run.issueId || t("overview.source.run")),
      status: wStatus,
      detail: runWaitingReason(run, t),
      target: { kind: "run", workflowId: run.workflowId, stageId: run.currentStageId },
    });
  }

  // Active tracker tasks with assignees.
  for (const task of args.tasks) {
    if (task.status === "done" || task.status === "todo" || task.status === "backlog") continue;
    const rawAssignee = task.assignee?.trim();
    const isYou = rawAssignee?.toLowerCase() === "you";
    const assignee = isYou ? youLabel : (rawAssignee || unassignedLabel);
    const key = isYou ? "person:you" : `agent:${assignee.toLowerCase()}`;
    const kind = isYou ? "person" : "agent";
    const g = ensure(key, assignee, kind);
    if (!g.tasks.some((existing) => existing.title === task.title)) {
      g.tasks.push({
        id: `u-task-${task.id}`,
        title: task.title,
        status: taskStatusToWorkStatus(task.status),
        target: task.url ? { kind: "pr", url: task.url, number: 0 } : { kind: "none" },
      });
    }
  }

  return Array.from(groups.values()).sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "person" ? -1 : 1;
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
            const stageSt = stageWorkStatus(matchingRun, stage);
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
        ? rollupRun(taskChildren.map((c) => c.status), runStatusToWorkStatus(matchingRun))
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
        const st = stageWorkStatus(run, stage);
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
      const runSt = runStatusToWorkStatus(run);
      const rollup = rollupRun(stageNodes.map((n) => n.status), runSt);
      return {
        id: `run:${run.workflowId}`,
        kind: "story",
        title: run.issueId || run.definitionId || t("overview.source.run"),
        subtitle: run.source === "tamma_ai" ? "Tamma AI" : undefined,
        status: rollup.status,
        rollup,
        onActivePath: runSt === "in_progress" || runSt === "in_review" || runSt === "waiting_on_person",
        reason: runWaitingReason(run, t),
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
      const st = stageWorkStatus(activeRun, stage);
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
        reason: stage.failure?.message ?? (isCurrent ? runWaitingReason(activeRun, t) : undefined),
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
