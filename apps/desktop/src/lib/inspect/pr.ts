/**
 * D5-4 PR / CI / branch-stack inspector model and the guarded checkpoint
 * restore. Normalizes `forge.pr.read`, `forge.ci.checks`, `stack.status` and
 * `worktree.list`; review comments are bound to the head SHA they were written
 * against, so a push makes them visibly stale instead of silently misplaced.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { BlockedInstallHostEntry, BlockedInstallReason } from "../ipc/types";

export interface PrView {
  number: number;
  title: string;
  state: string;
  draft: boolean;
  headSha: string;
  baseRef: string;
  headRef: string;
  url: string;
  stale: boolean;
  blockers: string[];
}

export function normalizePr(raw: unknown): PrView | null {
  const o = obj(raw);
  const pr = obj(o["pr"]);
  const number = nOrNull(pr["number"]);
  if (number === null) return null;
  const readiness = obj(o["readiness"]);
  return {
    number,
    title: s(pr["title"]),
    state: s(pr["state"], "open"),
    draft: b(pr["draft"]),
    headSha: s(pr["head_sha"]),
    baseRef: s(pr["base_ref"]),
    headRef: s(pr["head_ref"]),
    url: s(pr["url"]),
    stale: b(o["stale"]),
    blockers: arr(readiness["blockers"]).map((x) => (typeof x === "string" ? x : s(obj(x)["reason"]) || s(obj(x)["code"]))).filter(Boolean),
  };
}

export type CheckState = "passing" | "failing" | "pending" | "skipped";

export interface CheckView {
  id: string;
  name: string;
  state: CheckState;
  attempt: number;
  rerunnable: boolean;
}

function checkState(status: string, conclusion: string): CheckState {
  if (status && status !== "completed") return "pending";
  if (["success", "neutral"].includes(conclusion)) return "passing";
  if (["skipped", "cancelled"].includes(conclusion)) return "skipped";
  if (!conclusion) return "pending";
  return "failing";
}

export function normalizeChecks(raw: unknown): { headSha: string; stale: boolean; checks: CheckView[]; ready: boolean | null } {
  const o = obj(raw);
  const list = arr(o["latest"]).length ? arr(o["latest"]) : arr(o["checks"]);
  const readiness = obj(o["readiness"]);
  return {
    headSha: s(o["head_sha"]),
    stale: b(o["stale"]),
    ready: typeof readiness["ready"] === "boolean" ? (readiness["ready"] as boolean) : null,
    checks: list.map((c, i) => {
      const x = obj(c);
      return {
        id: s(x["check_id"]) || `check-${i}`,
        name: s(x["name"]) || "check",
        state: checkState(s(x["status"]), s(x["conclusion"])),
        attempt: n(x["attempt"], 1),
        rerunnable: b(x["rerunnable"]),
      };
    }),
  };
}

export function rollup(checks: readonly CheckView[]): CheckState {
  if (checks.some((c) => c.state === "failing")) return "failing";
  if (checks.some((c) => c.state === "pending")) return "pending";
  return checks.length ? "passing" : "pending";
}

export interface StackLayer {
  branch: string;
  number: number | null;
  state: string;
  drift: boolean;
  needsRestack: boolean;
}

export function normalizeStack(raw: unknown): { id: string; health: string; layers: StackLayer[] } {
  const o = obj(raw);
  const stack = obj(o["stack"]);
  const prs = arr(o["prs"]).map(obj);
  const observed = arr(o["observed"]).map(obj);
  const legs = arr(stack["legs"]).map(obj);
  return {
    id: s(stack["stack_id"]) || s(stack["id"]),
    health: s(o["health"], "clean"),
    layers: legs.map((leg) => {
      const branch = s(leg["branch"]);
      const pr = prs.find((p) => s(p["branch"]) === branch);
      const ob = observed.find((x) => s(x["branch"]) === branch) ?? {};
      return {
        branch,
        number: pr ? nOrNull(pr["number"]) : nOrNull(leg["pr_number"]),
        state: pr ? s(pr["state"]) : "local",
        drift: b(ob["drift"]),
        needsRestack: b(ob["needs_restack"]),
      };
    }),
  };
}

// -- Revision-bound review comments -------------------------------------------

export interface ReviewComment {
  id: string;
  path: string;
  line: number;
  body: string;
  /** Head SHA the reviewer read when writing it. */
  sha: string;
}

export function isStale(c: ReviewComment, headSha: string): boolean {
  return !!headSha && c.sha.toLowerCase() !== headSha.toLowerCase();
}

/** Only comments bound to the current head may be posted with it. */
export function postable(comments: readonly ReviewComment[], headSha: string): ReviewComment[] {
  return comments.filter((c) => !isStale(c, headSha) && c.body.trim().length > 0);
}

// -- Turn checkpoints & guarded restore ----------------------------------------

export interface Checkpoint {
  projectId?: string;
  threadId?: string;
  id: string;
  worktreeId: string;
  turnId: string;
  state: string;
  at: number;
  label: string;
  attributionClean: boolean;
}

export interface WorktreeDepsView {
  outcome: string;
  pendingReason: string | null;
  blockedHosts: BlockedInstallHostEntry[];
  upstreamProxyDetected: boolean;
}

export interface WorktreeView {
  id: string;
  branch: string;
  generation: number;
  ownership: string;
  dirty: boolean | null;
  ahead: number | null;
  behind: number | null;
  sizeBytes: number | null;
  sizeApproximate: boolean;
  projectId: string | null;
  threadId: string | null;
  runId: string | null;
  workflowId: string | null;
  prNumber: number | null;
  prUrl: string | null;
  deps?: WorktreeDepsView;
}

const bOrNull = (v: unknown): boolean | null => (typeof v === "boolean" ? v : null);

/**
 * Only ordinary public-registry blocks may be allowed directly from a standalone thread notice.
 * Private/internal addresses, link-local/metadata/reserved addresses, and Tamma's own ports are
 * shown with their reason and without an Allow button.
 */
export function isThreadAllowableReason(reason: BlockedInstallReason): boolean {
  return (
    reason === "host_not_allowed" ||
    reason === "port_not_allowed" ||
    reason === "plain_http_not_allowed"
  );
}

function normalizeWorktreeDeps(raw: unknown): WorktreeDepsView | null {
  if (!raw || typeof raw !== "object") return null;
  const d = obj(raw);
  const outcome = s(d["outcome"]);
  if (!outcome) return null;
  const blockedHosts: BlockedInstallHostEntry[] = arr(d["blocked_hosts"]).flatMap((item) => {
    const o = obj(item);
    const host = s(o["host"]);
    if (!host) return [];
    const rawPort = n(o["port"], 443);
    const port = rawPort >= 1 && rawPort <= 65535 ? Math.trunc(rawPort) : 443;
    const rawReason = s(o["reason"]);
    const knownReason: BlockedInstallReason | null =
      rawReason === "host_not_allowed" ||
      rawReason === "port_not_allowed" ||
      rawReason === "plain_http_not_allowed" ||
      rawReason === "private_address" ||
      rawReason === "unallowable_address" ||
      rawReason === "tamma_port"
        ? rawReason
        : null;
    const reason: BlockedInstallReason = knownReason ?? "unallowable_address";
    const requester = sOrNull(o["requester"]);
    return [
      {
        host,
        port,
        reason,
        canAllow: knownReason !== null && isThreadAllowableReason(knownReason),
        ...(requester ? { requester } : {}),
      },
    ];
  });
  return {
    outcome,
    pendingReason: sOrNull(d["pending_reason"]),
    blockedHosts,
    upstreamProxyDetected: b(d["upstream_proxy_detected"]),
  };
}

export function normalizeWorktrees(raw: unknown): WorktreeView[] {
  return arr(obj(raw)["worktrees"]).map((w) => {
    const o = obj(w);
    const deps = normalizeWorktreeDeps(o["deps"]);
    return {
      id: s(o["worktree_id"]),
      branch: s(o["branch"]),
      generation: n(o["generation"]),
      ownership: s(o["ownership_state"], "active"),
      dirty: bOrNull(o["dirty"]),
      ahead: nOrNull(o["ahead"]),
      behind: nOrNull(o["behind"]),
      sizeBytes: nOrNull(o["size_bytes"]),
      sizeApproximate: b(o["size_approximate"]),
      projectId: sOrNull(o["project_id"]),
      threadId: sOrNull(o["thread_id"]),
      runId: sOrNull(o["run_id"]),
      workflowId: sOrNull(o["workflow_id"]),
      prNumber: nOrNull(o["pr_number"]),
      prUrl: sOrNull(o["pr_url"]),
      ...(deps ? { deps } : {}),
    };
  });
}

export function shortWorktreeBranch(branch: string): string {
  return branch.startsWith("refs/heads/") ? branch.slice("refs/heads/".length) : branch;
}

export function formatWorktreeSize(bytes: number | null, approximate = false): string | null {
  if (bytes === null || !Number.isFinite(bytes) || bytes < 0) return null;
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const formatted = unit === 0 ? `${Math.round(value)} B` : `${value >= 10 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`;
  return approximate ? `~${formatted}` : formatted;
}

export interface WorktreeProjectGroup {
  key: string;
  projectId: string | null;
  label: string;
  rows: WorktreeView[];
}

export function groupWorktreesByProject(
  rows: readonly WorktreeView[],
  projects: readonly { id: string; name: string }[],
  unassignedLabel: string,
): WorktreeProjectGroup[] {
  const byProject = new Map<string, WorktreeView[]>();
  const unassigned: WorktreeView[] = [];
  for (const row of rows) {
    if (!row.projectId) {
      unassigned.push(row);
    } else {
      const bucket = byProject.get(row.projectId);
      if (bucket) bucket.push(row);
      else byProject.set(row.projectId, [row]);
    }
  }
  const groups: WorktreeProjectGroup[] = [];
  const seen = new Set<string>();
  for (const project of projects) {
    const bucket = byProject.get(project.id);
    if (bucket?.length) {
      groups.push({ key: project.id, projectId: project.id, label: project.name, rows: bucket });
      seen.add(project.id);
    }
  }
  for (const [projectId, bucket] of byProject) {
    if (!seen.has(projectId)) {
      groups.push({ key: projectId, projectId, label: projectId, rows: bucket });
    }
  }
  if (unassigned.length) {
    groups.push({ key: "__unassigned__", projectId: null, label: unassignedLabel, rows: unassigned });
  }
  return groups;
}

export interface RestoreGuard {
  allowed: boolean;
  reason: string | null;
  expectedGeneration: number | null;
}

/**
 * The restore trigger stays disabled unless the checkpoint is sealed, its
 * worktree is known (so the call is fenced on its generation) and active.
 * The user still confirms in a dialog; tammad re-checks the generation.
 */
export function restoreGuard(cp: Checkpoint | null, worktree: WorktreeView | null, live: boolean): RestoreGuard {
  if (!cp) return { allowed: false, reason: "Select a checkpoint", expectedGeneration: null };
  if (cp.state === "open") return { allowed: false, reason: "The turn is still open — wait for its checkpoint to seal", expectedGeneration: null };
  if (cp.state !== "sealed") return { allowed: false, reason: `Checkpoint is ${cp.state}`, expectedGeneration: null };
  if (!worktree) return { allowed: false, reason: live ? "The project files were not found" : "The state of the project files is unknown", expectedGeneration: null };
  if (worktree.ownership !== "active") return { allowed: false, reason: `Worktree is ${worktree.ownership}`, expectedGeneration: null };
  return { allowed: true, reason: null, expectedGeneration: worktree.generation };
}

/** CHECKPOINT.CAPTURE.SUCCEEDED payload → Checkpoint (live projection). */
export function checkpointFromEvent(p: Record<string, unknown>, at: number): Checkpoint | null {
  const id = sOrNull(p["checkpoint_id"]);
  const worktreeId = sOrNull(p["worktree_id"]);
  if (!id || !worktreeId) return null;
  const turnId = s(p["turn_id"]);
  return {
    id,
    worktreeId,
    turnId,
    ...(typeof p["projectId"] === "string" ? {projectId:p["projectId"]} : {}),
    ...(typeof p["thread_id"] === "string" ? {threadId:p["thread_id"]} : {}),
    state: s(p["state"], "sealed"),
    at,
    label: s(p["label"]) || (turnId ? `Turn ${turnId}` : id),
    attributionClean: s(obj(p["attribution"])["status"], "clean") === "clean",
  };
}
