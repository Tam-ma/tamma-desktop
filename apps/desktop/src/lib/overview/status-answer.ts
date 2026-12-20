/**
 * The Overview's Status section reads the `status-answer` flow (D15-26, tammad
 * `workflow.status_answer`): its reconciled claims (live sources win over docs and PR
 * bodies; the newest event wins) and the stale docs it found. Every line keeps the source
 * it was read from in that run; a claim without one is never shown.
 *
 * Pure decoding and mapping only: the store (`status-answer.svelte.ts`) asks tammad.
 */
import { arr, b, obj, s } from "../ipc/daemon-ops";
import type { MessageKey } from "../i18n/catalog.en";
import type { OverviewStatusLine, OverviewTranslator, SourceLink, SourceLinkKind } from "./model";

export type ClaimBucket = "done" | "waiting" | "next" | "other";

export interface StatusAnswerClaim {
  bucket: ClaimBucket;
  entityKey: string;
  statement: string;
  waitingOn: string | null;
  sourceId: string;
  sourceLink: string;
  state: string;
}

export interface StatusAnswerStale {
  entityKey: string;
  staleSourceId: string;
  staleLink: string;
  staleClaim: string;
  liveSourceId: string;
  liveLink: string;
  liveState: string;
  suggestedAction: string;
}

export interface StatusAnswer {
  projectId: string;
  workflowId: string;
  status: string;
  /** When tammad answered (ms since the epoch), or null when it did not say. */
  answeredAt: number | null;
  claims: StatusAnswerClaim[];
  stale: StatusAnswerStale[];
  sourcesChecked: string[];
  sourcesUnread: string[];
  notes: string[];
  /** The computed claim-source check passed: every claim was read in this run. */
  checkOk: boolean;
  link: string;
}

/** Where a source link leads. Only the routes Desktop opens itself and http(s) pages. */
export type ParsedLink =
  /** The run; Desktop has no view that lands on one of its events, so a `?cursor=` is dropped. */
  | { kind: "run"; workflowId: string }
  | { kind: "inbox" }
  | { kind: "url"; url: string; prNumber?: number }
  | { kind: "none" };

export interface OverviewStatusLines {
  done: OverviewStatusLine[];
  waiting: OverviewStatusLine[];
  next: OverviewStatusLine[];
  other: OverviewStatusLine[];
  staleFlags: OverviewStatusLine[];
}

const BUCKETS: readonly ClaimBucket[] = ["done", "waiting", "next", "other"];
const strings = (v: unknown): string[] => arr(v).filter((x): x is string => typeof x === "string" && x.length > 0);

export function decodeStatusAnswer(raw: unknown): StatusAnswer | null {
  const o = obj(raw);
  const workflowId = s(o["workflow_id"]);
  if (!workflowId || !Array.isArray(o["claims"])) return null;
  const claims: StatusAnswerClaim[] = [];
  for (const item of arr(o["claims"])) {
    const c = obj(item);
    const sourceLink = s(c["source_link"]);
    const sourceId = s(c["source_id"]);
    const statement = s(c["statement"]);
    // A claim with no source read in this run is never shown (the flow drops them too).
    if (!sourceLink || !sourceId || !statement) continue;
    const bucket = s(c["bucket"]) as ClaimBucket;
    const waitingOn = s(c["waiting_on"]);
    claims.push({
      bucket: BUCKETS.includes(bucket) ? bucket : "other",
      entityKey: s(c["entity_key"]),
      statement,
      waitingOn: waitingOn || null,
      sourceId,
      sourceLink,
      state: s(c["state"]),
    });
  }
  const stale: StatusAnswerStale[] = arr(o["stale_items"]).map((item) => {
    const x = obj(item);
    return {
      entityKey: s(x["entity_key"]),
      staleSourceId: s(x["stale_source_id"]),
      staleLink: s(x["stale_link"]),
      staleClaim: s(x["stale_claim"]),
      liveSourceId: s(x["live_source_id"]),
      liveLink: s(x["live_link"]),
      liveState: s(x["live_state"]),
      suggestedAction: s(x["suggested_action"]),
    };
  });
  const at = Date.parse(s(o["answered_at"]));
  return {
    projectId: s(o["project_id"]),
    workflowId,
    status: s(o["status"]),
    answeredAt: Number.isFinite(at) ? at : null,
    claims,
    stale: stale.filter((x) => x.staleClaim || x.entityKey),
    sourcesChecked: strings(o["sources_checked"]),
    sourcesUnread: strings(o["sources_unread"]),
    notes: strings(o["notes"]),
    checkOk: b(o["computed_check_ok"]),
    link: s(o["link"]),
  };
}

const PR_PATH = /\/pull\/(\d+)(?:[/?#]|$)/;

export function parseSourceLink(link: string): ParsedLink {
  const trimmed = link.trim();
  if (trimmed === "tamma://inbox") return { kind: "inbox" };
  if (trimmed.startsWith("tamma://workflow/")) {
    const rest = trimmed.slice("tamma://workflow/".length);
    const [rawId = ""] = rest.split("?", 1);
    let workflowId: string;
    try {
      workflowId = decodeURIComponent(rawId);
    } catch {
      return { kind: "none" };
    }
    return workflowId ? { kind: "run", workflowId } : { kind: "none" };
  }
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return { kind: "none" };
  }
  if (url.protocol !== "https:") return { kind: "none" };
  const pr = PR_PATH.exec(url.pathname);
  return pr ? { kind: "url", url: trimmed, prNumber: Number(pr[1]) } : { kind: "url", url: trimmed };
}

/** tammad's source names (`LiveSourceKind::label`, `LOCAL_LINKS_LABEL`) and their catalog keys. */
const SOURCE_NAME_KEYS: Record<string, MessageKey> = {
  "event store": "overview.sourceKind.eventStore",
  "decision board": "overview.sourceKind.decisionBoard",
  "workflow runs": "overview.sourceKind.workflowRuns",
  "thread history": "overview.sourceKind.threadHistory",
  "PRs & checks": "overview.sourceKind.pullRequests",
  "tracker issues": "overview.sourceKind.trackerIssues",
  approvals: "overview.sourceKind.approvals",
  "linked issues & PRs (local records)": "overview.sourceKind.localLinks",
};

/** A source name tammad read from, in the reader's language (an unknown one is shown as is). */
export function localizeSourceName(name: string, t: OverviewTranslator): string {
  const key = SOURCE_NAME_KEYS[name];
  return key ? t(key) : name;
}

/** The source family a claim was read from, by its `source_id` prefix (`run:`, `task:`, `event:`…). */
function sourceFamily(sourceId: string): string {
  const i = sourceId.indexOf(":");
  return i > 0 ? sourceId.slice(0, i) : "";
}

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/** A clickable source for one claim: a label naming the family, and the link it opens. */
export function sourceForClaim(sourceId: string, link: string, t: OverviewTranslator): SourceLink {
  const parsed = parseSourceLink(link);
  const family = sourceFamily(sourceId);
  const base = { link: parsed.kind === "none" ? undefined : link };
  if (parsed.kind === "url") {
    if (parsed.prNumber !== undefined) {
      return { ...base, kind: "pr", label: t("overview.source.pr", { number: parsed.prNumber }), url: parsed.url };
    }
    return { ...base, kind: family === "task" ? "decision" : "doc", label: hostOf(parsed.url), url: parsed.url };
  }
  const workflowId = parsed.kind === "run" ? parsed.workflowId : undefined;
  const byFamily: Record<string, { kind: SourceLinkKind; label: string }> = {
    task: { kind: "decision", label: t("overview.source.decision") },
    run: { kind: "run", label: t("overview.source.run") },
    event: { kind: "event", label: t("overview.source.event", { seq: sourceId.slice("event:".length) }) },
    thread: { kind: "thread", label: t("overview.source.thread") },
    "issue-link": { kind: "pr", label: t("overview.source.issueLink") },
  };
  const named = byFamily[family] ?? { kind: "event" as const, label: t("overview.source.record") };
  if (parsed.kind === "inbox") return { ...base, kind: "inbox", label: named.label };
  return { ...base, kind: named.kind, label: named.label, id: workflowId };
}

export function statusLinesFromAnswer(answer: StatusAnswer, t: OverviewTranslator): OverviewStatusLines {
  const out: OverviewStatusLines = { done: [], waiting: [], next: [], other: [], staleFlags: [] };
  const you = t("overview.actor.you");
  answer.claims.forEach((c, i) => {
    out[c.bucket].push({
      id: `${c.bucket}-${i}-${c.sourceId}`,
      text: c.statement,
      waitingOn: c.waitingOn ? (c.waitingOn.trim().toLowerCase() === "you" ? you : c.waitingOn) : undefined,
      source: sourceForClaim(c.sourceId, c.sourceLink, t),
    });
  });
  answer.stale.forEach((x, i) => {
    const source = x.staleLink
      ? sourceForClaim(x.staleSourceId, x.staleLink, t)
      : { kind: "doc" as const, label: t("overview.source.doc") };
    out.staleFlags.push({
      id: `stale-${i}-${x.staleSourceId || x.entityKey}`,
      text: x.staleClaim || x.entityKey,
      stale: true,
      staleNote: x.suggestedAction || undefined,
      source,
      live: x.liveLink ? parseSourceLink(x.liveLink) : undefined,
    });
  });
  return out;
}
