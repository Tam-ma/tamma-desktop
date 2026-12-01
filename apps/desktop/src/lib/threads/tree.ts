/**
 * D9-4 thread tree inspector model over `thread.tree` / `thread.list`.
 * Nested sub-threads with worktree / provider badges, the actions each node
 * allows (fork, merge-back, cancel), and the multi-provider review panel
 * matrix (children that share a `panel_id`).
 */
import { arr, n, obj, s, sOrNull } from "../ipc/daemon-ops";

export interface ThreadNode {
  id: string;
  title: string;
  role: string;
  workState: string;
  lastError?: string | null;
  /** Accounts this thread waits on because of their limits (empty for other waits). */
  waitingOn?: string[];
  status: string;
  provider: string | null;
  model: string | null;
  workspaceMode: string;
  branch: string | null;
  panelId: string | null;
  depth: number;
  children: ThreadNode[];
}

export function normalizeNode(raw: unknown, depth = 0): ThreadNode | null {
  const o = obj(raw);
  const id = sOrNull(o["thread_id"]);
  if (!id) return null;
  return {
    id,
    title: s(o["title"]) || id,
    role: s(o["role_id"]) || "agent",
    lastError: sOrNull(o["last_error"]),
    waitingOn: arr(o["waiting_on"]).filter((x): x is string => typeof x === "string"),
    workState: s(o["work_state"], "idle"),
    status: s(o["status"]) || s(o["work_state"], "idle"),
    provider: sOrNull(o["provider_instance_id"]),
    model: sOrNull(o["model_id"]),
    workspaceMode: s(o["workspace_mode"], "shared"),
    branch: sOrNull(o["branch"]),
    panelId: sOrNull(o["panel_id"]),
    depth: n(o["depth"], depth),
    children: arr(o["children"])
      .map((c) => normalizeNode(c, depth + 1))
      .filter((c): c is ThreadNode => c !== null),
  };
}

export function normalizeTree(raw: unknown): { root: ThreadNode | null; count: number } {
  const o = obj(raw);
  return { root: normalizeNode(o["root"]), count: n(o["threads"]) };
}

export interface FlatNode {
  node: ThreadNode;
  depth: number;
  hasChildren: boolean;
}

/** Depth-first flatten, skipping descendants of collapsed nodes. */
export function flatten(root: ThreadNode | null, collapsed: ReadonlySet<string> = new Set()): FlatNode[] {
  const out: FlatNode[] = [];
  const walk = (node: ThreadNode, depth: number) => {
    out.push({ node, depth, hasChildren: node.children.length > 0 });
    if (!collapsed.has(node.id)) for (const c of node.children) walk(c, depth + 1);
  };
  if (root) walk(root, 0);
  return out;
}

const TERMINAL = new Set(["completed", "cancelled", "failed", "merged"]);

export function isTerminal(node: ThreadNode): boolean {
  return TERMINAL.has(node.workState);
}

export interface NodeActions {
  fork: boolean;
  mergeBack: boolean;
  cancel: boolean;
}

/** Root threads cannot merge back or be cancelled from the inspector. */
export function actionsFor(node: ThreadNode, isRoot: boolean): NodeActions {
  const done = isTerminal(node);
  return {
    fork: !done,
    mergeBack: !isRoot && node.workspaceMode === "worktree" && node.workState === "completed",
    cancel: !isRoot && !done,
  };
}

export interface PanelColumn {
  threadId: string;
  provider: string;
  model: string;
  status: string;
}

export interface PanelMatrix {
  panelId: string;
  title: string;
  columns: PanelColumn[];
}

/** Review panels: sibling threads sharing a `panel_id`, one column per provider. */
export function panels(root: ThreadNode | null): PanelMatrix[] {
  const map = new Map<string, PanelMatrix>();
  const walk = (node: ThreadNode) => {
    if (node.panelId) {
      const m = map.get(node.panelId) ?? { panelId: node.panelId, title: node.title.replace(/\s*\(.*\)$/, ""), columns: [] };
      m.columns.push({ threadId: node.id, provider: node.provider ?? "unassigned", model: node.model ?? "—", status: node.status });
      map.set(node.panelId, m);
    }
    node.children.forEach(walk);
  };
  if (root) walk(root);
  return [...map.values()];
}

export function rootsOf(raw: unknown): { id: string; title: string; projectId: string }[] {
  return arr(obj(raw)["threads"])
    .map(obj)
    .filter((t) => !t["parent_thread_id"])
    .map((t) => ({ id: s(t["thread_id"]), title: s(t["title"]), projectId: s(t["project_id"]) }))
    .filter((t) => t.id);
}
