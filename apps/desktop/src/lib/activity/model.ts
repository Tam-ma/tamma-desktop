import { arr, b, n, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";

export type ActivityCategory =
  | "message"
  | "run"
  | "agent"
  | "decision"
  | "approval"
  | "change"
  | "error"
  | "account"
  | "usage"
  | "completion";

export type ActivityFilterKind = "all" | "decisions" | "approvals" | "changes" | "errors";

export interface ActivityDecision {
  id: string;
  action: string;
  actionLevel: number;
  automationLevel: number;
  choice: string | null;
  reason: string;
  answeredBy: string;
  outcome: string;
  /** `git · read · remote (git.fetch, 25)`; null for actions without one. */
  shape: string | null;
  scope: string | null;
  cost: string | null;
  parts: string[];
}

export interface ActivityLink {
  kind: "run" | "diff" | "pr";
  runId: string | null;
  checkpointId: string | null;
  url: string | null;
  number: number | null;
}

export interface ActivityItem {
  id: string;
  seq: string;
  at: string;
  projectId: string;
  runId: string | null;
  agentId: string | null;
  agentLabel: string | null;
  category: ActivityCategory;
  title: string;
  detail: string | null;
  tammaDecided: boolean;
  doneStamp: boolean;
  decision: ActivityDecision | null;
  link: ActivityLink | null;
}

export interface ActivityFacet {
  id: string;
  label: string;
}

export interface ActivityFacets {
  runs: ActivityFacet[];
  agents: ActivityFacet[];
}

export interface ActivityPage {
  items: ActivityItem[];
  hasMore: boolean;
  nextBeforeSeq: string | null;
  head: string;
  facets: ActivityFacets;
}

export interface ActivityUpdates {
  items: ActivityItem[];
  hasMore: boolean;
  nextAfterSeq: string;
  facets: ActivityFacets;
  reset: boolean;
}

export interface ReplayState {
  seq: string;
  run: { id: string; status: string; stage: string | null } | null;
}

// Older daemon payloads carry display text. Translate their fixed request labels at render time.
const REQUEST_ACTIVITY_TITLES = new Map<string, MessageKey>([
  ["Run started", "activity.request.started"],
  ["Run is waiting for an account", "activity.request.waitingForLimits"],
  ["Run is coding", "activity.request.coding"],
  ["Tamma AI paused the run", "activity.request.pausedByTammaAi"],
  ["Run is waiting", "activity.request.waiting"],
  ["Run needs you", "activity.request.needsDecision"],
  ["Tamma AI resumed the run", "activity.request.resumedByTammaAi"],
  ["Run resumed: an account is available again", "activity.request.resumedAfterLimits"],
  ["Run resumed", "activity.request.resumed"],
  ["Run preview completed", "activity.request.previewDone"],
  ["Run completed", "activity.request.completed"],
  ["Run failed", "activity.request.needsAttention"],
  ["Run stopped", "activity.request.cancelled"],
  ["Run was rejected", "activity.request.rejected"],
  ["A run stopped, so Tamma is looking at what to do next", "activity.request.nextStep"],
]);

export function activityTitle(title: string): string {
  const key = REQUEST_ACTIVITY_TITLES.get(title);
  return key ? i18n.t(key) : title;
}

export function requestFacetLabel(label: string): string {
  if (label.startsWith("Run ")) return i18n.t("worktrees.run", { id: label.slice(4) });
  if (label.endsWith(" run")) return i18n.t("activity.request.stage", { stage: label.slice(0, -4) });
  return label;
}

export function activityActionLabel(action: string): string {
  return action === "Control a run" ? i18n.t("activity.request.control") : action;
}

const CATEGORIES: readonly ActivityCategory[] = ["message", "run", "agent", "decision", "approval", "change", "error", "account", "usage", "completion"];
const LINKS = ["run", "diff", "pr"] as const;
const decimal = (value: unknown): string | null => {
  const text = typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? String(value) : sOrNull(value);
  return text && /^\d+$/.test(text) ? text : null;
};
const bounded = (value: unknown, max = 1000): string | null => {
  const text = sOrNull(value);
  return text && text.length <= max && !/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(text) ? text : null;
};

function decision(raw: unknown): ActivityDecision | null {
  const value = obj(raw);
  const id = bounded(value["id"], 256);
  const action = bounded(value["action"], 160);
  const reason = bounded(value["reason"], 500);
  const answeredBy = bounded(value["answered_by"], 64);
  const outcome = bounded(value["outcome"], 64);
  if (!id || !action || !reason || !answeredBy || !outcome) return null;
  return {
    id,
    action,
    actionLevel: Math.max(0, Math.min(101, Math.trunc(n(value["action_level"])))),
    automationLevel: Math.max(0, Math.min(100, Math.trunc(n(value["automation_level"])))),
    choice: bounded(value["choice"], 100),
    reason,
    answeredBy,
    outcome,
    shape: bounded(value["shape"], 200),
    scope: bounded(value["scope"], 32),
    cost: bounded(value["cost"], 32),
    parts: Array.isArray(value["parts"])
      ? (value["parts"] as unknown[]).slice(0, 16).flatMap((p) => {
          const text = bounded(p, 120);
          return text ? [text] : [];
        })
      : [],
  };
}

function link(raw: unknown): ActivityLink | null {
  const value = obj(raw);
  const kind = s(value["kind"]) as ActivityLink["kind"];
  if (!LINKS.includes(kind)) return null;
  const rawNumber = n(value["number"], -1);
  return {
    kind,
    runId: bounded(value["run_id"], 256),
    checkpointId: bounded(value["checkpoint_id"], 256),
    url: bounded(value["url"], 2048),
    number: rawNumber > 0 ? Math.trunc(rawNumber) : null,
  };
}

export function normalizeActivityItem(raw: unknown): ActivityItem | null {
  const value = obj(raw);
  const id = bounded(value["id"], 256);
  const seq = decimal(value["seq"]);
  const at = bounded(value["at"], 64);
  const projectId = bounded(value["project_id"], 256);
  const category = s(value["category"]) as ActivityCategory;
  const title = bounded(value["title"], 300);
  if (!id || !seq || !at || !projectId || !title || !CATEGORIES.includes(category)) return null;
  return {
    id,
    seq,
    at,
    projectId,
    runId: bounded(value["run_id"], 256),
    agentId: bounded(value["agent_id"], 256),
    agentLabel: bounded(value["agent_label"], 100),
    category,
    title,
    detail: bounded(value["detail"]),
    tammaDecided: b(value["tamma_decided"]),
    doneStamp: b(value["done_stamp"]),
    decision: decision(value["decision"]),
    link: link(value["link"]),
  };
}

function facets(raw: unknown): ActivityFacets {
  const value = obj(raw);
  const rows = (key: string): ActivityFacet[] => arr(value[key]).flatMap((raw) => {
    const row = obj(raw);
    const id = bounded(row["id"], 256);
    const label = bounded(row["label"], 256);
    return id && label ? [{ id, label }] : [];
  });
  return { runs: rows("runs"), agents: rows("agents") };
}

export function normalizeActivityPage(raw: unknown): ActivityPage {
  const value = obj(raw);
  return {
    items: arr(value["items"]).map(normalizeActivityItem).filter((item): item is ActivityItem => item !== null),
    hasMore: b(value["has_more"]),
    nextBeforeSeq: decimal(value["next_before_seq"]),
    head: decimal(value["head"]) ?? "0",
    facets: facets(value["facets"]),
  };
}

export function normalizeActivityUpdates(raw: unknown, afterSeq: string): ActivityUpdates {
  const value = obj(raw);
  return {
    items: arr(value["items"]).map(normalizeActivityItem).filter((item): item is ActivityItem => item !== null),
    hasMore: b(value["has_more"]),
    nextAfterSeq: decimal(value["next_after_seq"]) ?? afterSeq,
    facets: facets(value["facets"]),
    reset: b(value["reset"]),
  };
}

export function compareActivitySeq(a: string, b: string): number {
  const x = a.replace(/^0+(?=\d)/, "");
  const y = b.replace(/^0+(?=\d)/, "");
  return x.length !== y.length ? x.length - y.length : x === y ? 0 : x > y ? 1 : -1;
}

/** Newest first, stable for equal sequences, and idempotent for repeated live pages. */
export function mergeActivityItems(current: readonly ActivityItem[], incoming: readonly ActivityItem[]): ActivityItem[] {
  const byId = new Map<string, ActivityItem>();
  for (const item of [...current, ...incoming]) byId.set(item.id, item);
  return [...byId.values()].sort((a, b) => compareActivitySeq(b.seq, a.seq) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

export function normalizeReplaySteps(raw: unknown): { steps: ActivityItem[]; truncated: boolean } {
  const value = obj(raw);
  return {
    steps: arr(value["steps"]).map(normalizeActivityItem).filter((item): item is ActivityItem => item !== null),
    truncated: b(value["truncated"]),
  };
}

export function normalizeReplayState(raw: unknown): ReplayState {
  const value = obj(raw);
  const run = obj(value["run"]);
  const id = bounded(run["id"], 256);
  const status = bounded(run["status"], 64);
  return {
    seq: decimal(value["seq"]) ?? "0",
    run: id && status ? { id, status, stage: bounded(run["stage"], 100) } : null,
  };
}
