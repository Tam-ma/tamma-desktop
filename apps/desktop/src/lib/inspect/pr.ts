/**
 * D5-4 PR / CI / branch-stack inspector model and the guarded checkpoint
 * restore. Normalizes `forge.pr.read`, `forge.ci.checks`, `stack.status` and
 * `worktree.list`; review comments are bound to the head SHA they were written
 * against, so a push makes them visibly stale instead of silently misplaced.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";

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

export interface WorktreeView {
  id: string;
  branch: string;
  generation: number;
  ownership: string;
  dirty: boolean;
}

export function normalizeWorktrees(raw: unknown): WorktreeView[] {
  return arr(obj(raw)["worktrees"]).map((w) => {
    const o = obj(w);
    return {
      id: s(o["worktree_id"]),
      branch: s(o["branch"]),
      generation: n(o["generation"]),
      ownership: s(o["ownership_state"], "active"),
      dirty: b(o["dirty"]),
    };
  });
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
