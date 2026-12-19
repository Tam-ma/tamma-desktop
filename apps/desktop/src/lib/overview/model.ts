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

export type SourceLinkKind = "decision" | "event" | "run" | "thread" | "pr" | "doc";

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

function runWaitingReason(run: WorkflowRunState): string | undefined {
  if (run.failure?.message) return run.failure.message;
  if (run.reason) return run.reason;
  if (run.codingStalled) return `Stalled at ${run.codingStalled.step ?? run.codingStalled.kind}`;
  if (run.codingAsks) return `Needs your answer on ${run.codingAsks.step ?? run.codingAsks.kind}`;
  if (run.waitingForLimits) return `Waiting on account limit reset (${run.waitingForLimits.accounts.join(", ")})`;
  if (run.status === "waiting") return "Waiting for approval or input";
  if (run.status === "escalated") return "Escalated to you";
  return undefined;
}

function formatDocumentBody(body: Record<string, unknown> | null | undefined): string | null {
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
}

export function buildOverviewModel({ state, approvals, lawhEnabled }: BuildOverviewInput): OverviewModel {
  const project =
    state.projects.find((p) => p.id === state.activeProjectId) ??
    state.projects.find((p) => !p.scratch) ??
    state.projects[0] ??
    null;

  const projectId = project?.id ?? null;
  const projectRuns = Object.values(state.workflowRuns)
    .filter((r) => !projectId || r.projectId === projectId)
    .sort((a, b) => b.updatedAt - a.updatedAt);

  const projectTasks = state.tasks.filter((t) => !projectId || !t.projectId || t.projectId === projectId);
  const projectMilestones = state.milestones.filter((m) => !projectId || !m.projectId || m.projectId === projectId);
  const projectSubThreads = state.subThreads.filter((s) => !projectId || s.projectId === projectId);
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
  });

  const byUser = buildUserGroups({
    runs: projectRuns,
    tasks: projectTasks,
    subThreads: projectSubThreads,
    decisions: projectDecisions,
    approvals: projectApprovals,
  });

  const tree = project
    ? buildStatusTree({
        project,
        milestones: projectMilestones,
        tasks: projectTasks,
        runs: projectRuns,
        subThreads: projectSubThreads,
        decisions: projectDecisions,
      })
    : null;

  const subway = buildSubwayMap({
    project,
    runs: projectRuns,
    tasks: projectTasks,
    subThreads: projectSubThreads,
  });

  const docs = buildActiveDocs({
    runs: projectRuns,
    decisions: projectDecisions,
    completions: projectCompletions,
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
}): OverviewStatusSummary {
  const done: OverviewStatusLine[] = [];
  const waiting: OverviewStatusLine[] = [];
  const next: OverviewStatusLine[] = [];
  const staleFlags: OverviewStatusLine[] = [];

  // 1. Live decisions (decided -> done; pending -> waiting on you; stale -> flagged).
  for (const d of args.decisions) {
    if (d.lawhStatus === "stale") {
      staleFlags.push({
        id: `stale-dec-${d.id}`,
        text: d.title,
        stale: true,
        staleNote: "Marked stale against newer live events",
        source: { kind: "decision", label: d.pageId ? `Decision ${d.key ?? d.id}` : d.title, id: d.id, url: d.url || undefined },
      });
    }
    if (d.status === "decided") {
      const choice = d.options.find((o) => o.id === d.lockedOption)?.label ?? d.lockedOption ?? "Decided";
      done.push({
        id: `done-dec-${d.id}`,
        text: `${d.title}: ${choice}`,
        source: { kind: "decision", label: d.key ? `decision:${d.key}` : "Decision", id: d.id, url: d.url || undefined },
      });
    } else {
      waiting.push({
        id: `wait-dec-${d.id}`,
        text: d.title,
        waitingOn: "You",
        source: { kind: "decision", label: d.source === "task" ? "Task gate" : "Decision", id: d.id, url: d.url || undefined },
      });
    }
  }

  // 2. Pending tool/action approvals.
  for (const a of args.approvals) {
    waiting.push({
      id: `wait-appr-${a.turnId}-${a.requestId}`,
      text: a.summary || a.toolName,
      waitingOn: "You",
      source: { kind: "event", label: `approval:${a.toolName}`, id: a.requestId },
    });
  }

  // 3. Workflow runs (done, waiting, active/next).
  for (const run of args.runs) {
    const label = run.issueId || run.definitionId || run.workflowId;
    const wStatus = runStatusToWorkStatus(run);
    if (wStatus === "done") {
      done.push({
        id: `done-run-${run.workflowId}`,
        text: `${label} completed`,
        source: { kind: "run", label: `run:${run.workflowId}`, id: run.workflowId },
      });
    } else if (wStatus === "waiting_on_person" || wStatus === "blocked") {
      waiting.push({
        id: `wait-run-${run.workflowId}`,
        text: `${label} — ${runWaitingReason(run) ?? wStatus}`,
        waitingOn: run.waitingForLimits ? "Account reset" : "You",
        source: { kind: "run", label: `run:${run.workflowId}`, id: run.workflowId },
      });
    } else {
      const stage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
      next.push({
        id: `next-run-${run.workflowId}`,
        text: stage ? `${label}: ${stage.title || stage.stageId}` : `${label} in progress`,
        source: { kind: "run", label: `run:${run.workflowId}`, id: run.workflowId },
      });
    }
  }

  // 4. Completions & explicit next steps.
  for (const comp of args.completions) {
    if (comp.verdict === "all_done" || comp.verdict === "ready_to_merge") {
      done.push({
        id: `done-comp-${comp.id}`,
        text: comp.summary || `Run ${comp.workflowId} passed done checks`,
        source: { kind: "event", label: `completion:${comp.workflowId}`, id: comp.workflowId },
      });
    }
    if (comp.nextStep && !comp.closed) {
      next.push({
        id: `next-comp-${comp.id}`,
        text: comp.nextStep.label,
        source: { kind: "run", label: `run:${comp.workflowId}`, id: comp.workflowId },
      });
    }
  }

  // 5. PR status & stale-PR check.
  if (args.project?.pr) {
    const pr = args.project.pr;
    if (pr.state === "merged") {
      done.push({
        id: `done-pr-${pr.number}`,
        text: `PR #${pr.number} merged`,
        source: { kind: "pr", label: `PR #${pr.number}`, url: pr.url },
      });
    } else if (pr.checks === "failing") {
      waiting.push({
        id: `wait-pr-${pr.number}`,
        text: `PR #${pr.number} checks failing`,
        waitingOn: "CI / fix",
        source: { kind: "pr", label: `PR #${pr.number}`, url: pr.url },
      });
    } else {
      next.push({
        id: `next-pr-${pr.number}`,
        text: `PR #${pr.number} (${pr.state}, checks ${pr.checks})`,
        source: { kind: "pr", label: `PR #${pr.number}`, url: pr.url },
      });
    }
  }

  // 6. Pending start proposals in the thread.
  for (const item of args.threadItems) {
    if (item.kind === "activity" && item.proposalId) {
      waiting.push({
        id: `wait-prop-${item.proposalId}`,
        text: item.label,
        waitingOn: "You",
        source: { kind: "event", label: "Start approval", id: item.proposalId },
      });
    }
  }

  // 7. Queued / done tracker tasks if no runs filled them yet.
  for (const t of args.tasks) {
    if (t.status === "done" && done.length < 6) {
      done.push({
        id: `done-task-${t.id}`,
        text: t.title,
        source: { kind: "event", label: t.id, url: t.url || undefined },
      });
    } else if ((t.status === "todo" || t.status === "backlog") && next.length < 6) {
      next.push({
        id: `next-task-${t.id}`,
        text: t.title,
        source: { kind: "event", label: t.id, url: t.url || undefined },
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
}): OverviewUserGroup[] {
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
    ensure("person:you", "You", "person").tasks.push({
      id: `u-dec-${d.id}`,
      title: d.title,
      status: "waiting_on_person",
      detail: d.source === "task" ? "Workflow gate" : "Decision",
      target: { kind: "decision", decisionId: d.id },
    });
  }
  for (const a of args.approvals) {
    ensure("person:you", "You", "person").tasks.push({
      id: `u-appr-${a.turnId}-${a.requestId}`,
      title: a.summary || a.toolName,
      status: "waiting_on_person",
      detail: "Approval requested",
      target: { kind: "none" },
    });
  }

  // Active sub-threads grouped by agent/role.
  for (const sub of args.subThreads) {
    if (sub.status === "done") continue;
    const role = sub.agent || "agent";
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

  // Active workflow runs without sub-threads belong to orchestrator/active stage.
  for (const run of args.runs) {
    const wStatus = runStatusToWorkStatus(run);
    if (wStatus === "done") continue;
    const hasSub = args.subThreads.some((s) => s.workflowId === run.workflowId && s.status !== "done");
    if (hasSub) continue;
    const stage = run.currentStageId ? run.stages[run.currentStageId] : undefined;
    const actor = wStatus === "waiting_on_person" ? "You" : "Orchestrator";
    const kind = wStatus === "waiting_on_person" ? "person" : "agent";
    ensure(`${kind}:${actor.toLowerCase()}`, actor, kind).tasks.push({
      id: `u-run-${run.workflowId}`,
      title: stage ? `${run.issueId || run.workflowId} · ${stage.title || stage.stageId}` : (run.issueId || run.workflowId),
      status: wStatus,
      detail: runWaitingReason(run),
      target: { kind: "run", workflowId: run.workflowId, stageId: run.currentStageId },
    });
  }

  // Active tracker tasks with assignees.
  for (const t of args.tasks) {
    if (t.status === "done" || t.status === "todo" || t.status === "backlog") continue;
    const assignee = t.assignee?.trim() || "Unassigned";
    const key = assignee === "You" ? "person:you" : `agent:${assignee.toLowerCase()}`;
    const kind = assignee === "You" ? "person" : "agent";
    const g = ensure(key, assignee, kind);
    if (!g.tasks.some((existing) => existing.title === t.title)) {
      g.tasks.push({
        id: `u-task-${t.id}`,
        title: t.title,
        status: taskStatusToWorkStatus(t.status),
        target: t.url ? { kind: "pr", url: t.url, number: 0 } : { kind: "none" },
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
}): OverviewTreeNode {
  const epicNodes: OverviewTreeNode[] = [];

  // 1. Milestones as Epics -> their Tasks as Stories/Tasks.
  const usedTaskIds = new Set<string>();
  for (const ms of args.milestones) {
    const msTasks = args.tasks.filter((t) => t.milestoneId === ms.id);
    const storyNodes: OverviewTreeNode[] = msTasks.map((t) => {
      usedTaskIds.add(t.id);
      const st = taskStatusToWorkStatus(t.status);
      const matchingRun = args.runs.find((r) => r.issueId === t.id);
      const taskChildren: OverviewTreeNode[] = matchingRun
        ? Object.values(matchingRun.stages).map((stage) => {
            const stageSt = stageStatusToWorkStatus(stage.status, stage.title || stage.stageId);
            return {
              id: `stage:${matchingRun.workflowId}:${stage.stageId}`,
              kind: "task",
              title: stage.title || stage.stageId,
              status: stageSt,
              rollup: rollupStatuses([], stageSt),
              onActivePath: matchingRun.currentStageId === stage.stageId && matchingRun.status === "running",
              reason: stage.failure?.message,
              target: stage.documentId
                ? { kind: "doc", docId: stage.documentId, title: stage.title || stage.stageId, docType: "plan" }
                : { kind: "run", workflowId: matchingRun.workflowId, stageId: stage.stageId },
              children: [],
            };
          })
        : [];
      const rollup = taskChildren.length
        ? rollupStatuses(taskChildren.map((c) => c.status), st)
        : rollupStatuses([], st);
      const onActivePath =
        rollup.status === "in_progress" ||
        rollup.status === "in_review" ||
        rollup.status === "waiting_on_person" ||
        taskChildren.some((c) => c.onActivePath);
      return {
        id: `story:${t.id}`,
        kind: "story",
        title: t.title,
        subtitle: t.assignee ?? undefined,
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
      subtitle: ms.targetDate ? `Target ${ms.targetDate}` : undefined,
      status: rollup.status,
      rollup,
      onActivePath: storyNodes.some((s) => s.onActivePath) || rollup.status === "in_progress",
      target: storyNodes[0]?.target ?? { kind: "none" },
      children: storyNodes,
    });
  }

  // 2. Runs not linked to a milestone task appear under an "Active Workflows" epic.
  const unlinkedRuns = args.runs.filter((r) => !r.issueId || !usedTaskIds.has(r.issueId));
  if (unlinkedRuns.length > 0) {
    const runStories: OverviewTreeNode[] = unlinkedRuns.map((run) => {
      const stages = Object.values(run.stages);
      const stageNodes: OverviewTreeNode[] = stages.map((stage) => {
        const st = stageStatusToWorkStatus(stage.status, stage.title || stage.stageId);
        return {
          id: `stage:${run.workflowId}:${stage.stageId}`,
          kind: "task",
          title: stage.title || stage.stageId,
          status: st,
          rollup: rollupStatuses([], st),
          onActivePath: run.currentStageId === stage.stageId && run.status !== "completed",
          reason: stage.failure?.message,
          target: stage.documentId
            ? { kind: "doc", docId: stage.documentId, title: stage.title || stage.stageId, docType: "plan" }
            : { kind: "run", workflowId: run.workflowId, stageId: stage.stageId },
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
      const rollup = stageNodes.length
        ? rollupStatuses(stageNodes.map((n) => n.status), runSt)
        : rollupStatuses([], runSt);
      return {
        id: `run:${run.workflowId}`,
        kind: "story",
        title: run.issueId || run.definitionId || run.workflowId,
        subtitle: run.source === "tamma_ai" ? "Tamma AI" : "Local",
        status: rollup.status,
        rollup,
        onActivePath: runSt === "in_progress" || runSt === "in_review" || runSt === "waiting_on_person",
        reason: runWaitingReason(run),
        target: { kind: "run", workflowId: run.workflowId, stageId: run.currentStageId },
        children: stageNodes,
      };
    });
    const rollup = rollupStatuses(runStories.map((s) => s.status), "in_progress");
    epicNodes.push({
      id: "epic:workflows",
      kind: "epic",
      title: "Active Runs",
      status: rollup.status,
      rollup,
      onActivePath: runStories.some((s) => s.onActivePath),
      target: runStories[0]?.target ?? { kind: "none" },
      children: runStories,
    });
  }

  // 3. Remaining ungrouped tracker tasks.
  const remainingTasks = args.tasks.filter((t) => !usedTaskIds.has(t.id));
  if (remainingTasks.length > 0) {
    const taskNodes: OverviewTreeNode[] = remainingTasks.map((t) => {
      const st = taskStatusToWorkStatus(t.status);
      return {
        id: `task:${t.id}`,
        kind: "task",
        title: t.title,
        subtitle: t.assignee ?? undefined,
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
      title: "Tasks",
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

  return {
    id: `project:${args.project.id}`,
    kind: "project",
    title: args.project.name,
    subtitle: args.project.branch ?? undefined,
    status: projectRollup.status,
    rollup: projectRollup,
    onActivePath: true,
    target: args.decisions[0]
      ? { kind: "decision", decisionId: args.decisions[0].id }
      : { kind: "none" },
    children: epicNodes,
  };
}

function buildSubwayMap(args: {
  project: Project | null;
  runs: WorkflowRunState[];
  tasks: TaskItem[];
  subThreads: SubThread[];
}): OverviewSubwayMap {
  const activeRun =
    args.runs.find((r) => r.status === "running" || r.status === "waiting" || r.status === "escalated") ??
    args.runs[0] ??
    null;

  const stations: SubwayStation[] = [];
  let lineTitle = args.project?.name ?? "Task Queue";

  if (activeRun) {
    lineTitle = activeRun.issueId || activeRun.definitionId || activeRun.workflowId;
    const stages = Object.values(activeRun.stages);
    const runSubs = args.subThreads.filter((s) => s.workflowId === activeRun.workflowId || !s.workflowId);
    for (let i = 0; i < stages.length; i++) {
      const stage = stages[i]!;
      const st = stageStatusToWorkStatus(stage.status, stage.title || stage.stageId);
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
              role: sub.agent || "agent",
              status: stageStatusToWorkStatus(sub.status, sub.title),
              reason: sub.failure?.message ?? (sub.status === "waiting" ? "Waiting on input" : undefined),
              colorVar: BRANCH_COLOR_VARS[bIdx % BRANCH_COLOR_VARS.length]!,
              rejoinIndex: Math.min(i + 1, Math.max(stages.length - 1, i)),
              target: { kind: "thread", threadId: sub.id },
            }))
        : [];
      stations.push({
        id: `st:${activeRun.workflowId}:${stage.stageId}`,
        title: stage.title || stage.stageId,
        status: st,
        isCurrent,
        reason: stage.failure?.message ?? (isCurrent ? runWaitingReason(activeRun) : undefined),
        branches,
        target: { kind: "run", workflowId: activeRun.workflowId, stageId: stage.stageId },
      });
    }
  }

  // Append queued/planned project tasks as upcoming stations on the same line.
  const orderedTasks = [...args.tasks].sort((a, b) => {
    const rank = (s: TaskItem["status"]): number =>
      s === "done" ? 0 : s === "in_progress" || s === "in_review" ? 1 : 2;
    return rank(a.status) - rank(b.status);
  });
  for (const t of orderedTasks) {
    if (stations.some((s) => s.title === t.title)) continue;
    const st = taskStatusToWorkStatus(t.status);
    stations.push({
      id: `st:task:${t.id}`,
      title: t.title,
      detail: t.assignee ?? undefined,
      status: st,
      isCurrent: false,
      reason: st === "blocked" ? "Blocked on dependency or review" : undefined,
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
    const parallelSubs = args.subThreads.filter((s) => s.status !== "done").slice(0, 3);
    if (parallelSubs.length > 0) {
      stations[currentIndex]!.branches = parallelSubs.map((sub, bIdx) => ({
        id: `br-${sub.id}`,
        label: sub.title,
        role: sub.agent || "agent",
        status: stageStatusToWorkStatus(sub.status, sub.title),
        reason: sub.failure?.message ?? (sub.status === "waiting" ? "Waiting on input" : undefined),
        colorVar: BRANCH_COLOR_VARS[bIdx % BRANCH_COLOR_VARS.length]!,
        rejoinIndex: Math.min(currentIndex + 1, stations.length - 1),
        target: { kind: "thread", threadId: sub.id },
      }));
    }
  }

  return { lineTitle, stations, currentIndex };
}

function classifyDocType(raw: string | null | undefined, title: string): "spec" | "design" | "plan" | null {
  const probe = `${raw ?? ""} ${title}`.toLowerCase();
  if (probe.includes("spec") || probe.includes("requirement")) return "spec";
  if (probe.includes("design") || probe.includes("ux") || probe.includes("architecture")) return "design";
  if (probe.includes("plan") || probe.includes("brief") || probe.includes("test-plan")) return "plan";
  return null;
}

function buildActiveDocs(args: {
  runs: WorkflowRunState[];
  decisions: LawhDecision[];
  completions: RunCompletionItem[];
}): OverviewDocItem[] {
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
        source: { kind: "decision", label: d.documentType ?? docType, id: d.id, url: d.url || undefined },
        stale: d.lawhStatus === "stale",
      });
    }
  }

  for (const run of args.runs) {
    for (const stage of Object.values(run.stages)) {
      if (!stage.documentId) continue;
      const docType = classifyDocType(stage.stageId, stage.title);
      if (!docType || byType.has(docType)) continue;
      byType.set(docType, {
        id: stage.documentId,
        docType,
        title: stage.title || `${docType} (${run.issueId || run.workflowId})`,
        acceptance: stage.status === "done" ? "accepted" : stage.status === "waiting" ? "in_review" : "draft",
        summary: `Produced by ${run.issueId || run.workflowId} (${stage.stageId})`,
        body: null,
        source: { kind: "doc", label: stage.stageId, id: stage.documentId },
      });
    }
  }

  const order: ("spec" | "design" | "plan")[] = ["spec", "design", "plan"];
  return order.flatMap((t) => {
    const existing = byType.get(t);
    return existing ? [existing] : [];
  });
}
