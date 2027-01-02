/**
 * The main chat's live cards as rows of the conversation. Requirements runs, debug and coding
 * runs, tool approvals, caller-info notices and a question about the project's Git settings each become a row placed by the time it
 * happened, among the messages, so the thread reads in order and every card stays answerable
 * where it is. There is no separate box of cards under the thread.
 */
import type { BlocksV1CardItem, BlocksV1EndReportItem, OrcItem } from "../ipc/types";
import { waitsForBrainRun, type BrainWait } from "../brain/tamma-ai";
import { itemAwaitsPerson } from "./completion";

/** The live card a row shows; the row component reads the card's current data from its store. */
export type ChatCardRef =
  | { card: "requirements"; runId: string }
  | { card: "devrun"; runId: string }
  | { card: "approval"; turnId: string; requestId: string }
  | { card: "caller_info"; noticeId: string }
  | { card: "git_programs"; projectId: string }
  | { card: "claude_extensions"; projectId: string };

/** A live card as a row of the main chat. */
export type ChatCardRow = ChatCardRef & {
  kind: "chat_card";
  /** Stable and distinct from every thread item's id (`card:` prefix). */
  id: string;
  /** When it happened: where it sits in the thread. */
  at: number;
  /** When it last started to wait on the person; `null` while it does not wait. */
  waitsSince: number | null;
};

/** One row of the main chat: a thread item or a live card. */
export type ChatRow = OrcItem | ChatCardRow;

/** The row id of a pending approval's card. */
export function approvalRowId(approval: { turnId: string; requestId: string }): string {
  return `card:approval:${approval.turnId}/${approval.requestId}`;
}

interface RunLike {
  runId: string;
  waitingForYou: boolean;
  startedAtMs: number;
  updatedAtMs: number;
}

interface ApprovalLike {
  turnId: string;
  requestId: string;
  /** When the agent asked (tammad's `requested_at_ms`). */
  requestedAt?: number | null;
  /** When Desktop first saw it, for a daemon that does not say when it was asked. */
  seenAt?: number;
}

interface NoticeLike {
  id: string;
  at?: number;
}

export interface LiveCards {
  requirements: readonly RunLike[];
  devruns: readonly RunLike[];
  approvals: readonly ApprovalLike[];
  callerInfo: readonly NoticeLike[];
  /** The question a step stopped at (its fingerprint: another question is another card). */
  gitPrograms?: { projectId: string; fingerprint: string } | null;
  /** Unapproved repository Claude MCP servers or plugins noticed during a turn. */
  claudeExtensions?: { projectId: string; fingerprint: string } | null;
}

/**
 * First time each card without a time of its own was seen, so its place never moves. Desktop
 * stamps approvals and notices itself, so this is only a fallback. It is never pruned by what
 * one project shows (another project's cards keep their times); the oldest entries go once it
 * holds `FIRST_SEEN_MAX`.
 */
const firstSeen = new Map<string, number>();
const FIRST_SEEN_MAX = 512;

function seen(id: string, now: number): number {
  const at = firstSeen.get(id);
  if (at !== undefined) return at;
  firstSeen.set(id, now);
  if (firstSeen.size > FIRST_SEEN_MAX) {
    const oldest = firstSeen.keys().next().value;
    if (oldest !== undefined) firstSeen.delete(oldest);
  }
  return now;
}

/** The project's live cards as chat rows (not yet placed among the messages). */
export function chatCardRows(cards: LiveCards, now = Date.now()): ChatCardRow[] {
  const rows: ChatCardRow[] = [];
  const run = (card: "requirements" | "devrun", r: RunLike): ChatCardRow => ({
    kind: "chat_card",
    card,
    runId: r.runId,
    id: `card:${card}:${r.runId}`,
    at: r.startedAtMs,
    // A run's update time while it waits is when it stopped to ask.
    waitsSince: r.waitingForYou ? Math.max(r.startedAtMs, r.updatedAtMs) : null,
  });
  for (const r of cards.requirements) rows.push(run("requirements", r));
  for (const r of cards.devruns) rows.push(run("devrun", r));
  for (const a of cards.approvals) {
    const id = approvalRowId(a);
    const at = a.requestedAt ?? a.seenAt ?? seen(id, now);
    rows.push({ kind: "chat_card", card: "approval", turnId: a.turnId, requestId: a.requestId, id, at, waitsSince: at });
  }
  for (const n of cards.callerInfo) {
    const id = `card:caller_info:${n.id}`;
    const at = n.at ?? seen(id, now);
    // A notice is news when it arrives; it waits only to be dismissed.
    rows.push({ kind: "chat_card", card: "caller_info", noticeId: n.id, id, at, waitsSince: at });
  }
  if (cards.gitPrograms) {
    const { projectId, fingerprint } = cards.gitPrograms;
    const id = `card:git_programs:${projectId}:${fingerprint}`;
    const at = seen(id, now);
    rows.push({ kind: "chat_card", card: "git_programs", projectId, id, at, waitsSince: at });
  }
  if (cards.claudeExtensions) {
    const { projectId, fingerprint } = cards.claudeExtensions;
    const id = `card:claude_extensions:${projectId}:${fingerprint}`;
    const at = seen(id, now);
    rows.push({ kind: "chat_card", card: "claude_extensions", projectId, id, at, waitsSince: at });
  }
  return rows;
}

/**
 * The conversation as shown: the thread and the reply still streaming, in their own order, with
 * each card placed after the last row that happened at or before it. Cards that happened at the
 * same moment keep the order given. Nothing is moved out of time order to stay at the end.
 */
export function placeCards(
  base: readonly OrcItem[],
  cards: readonly (ChatCardRow | BlocksV1CardItem | BlocksV1EndReportItem)[],
): ChatRow[] {
  if (cards.length === 0) return [...base];
  const sorted = cards
    .map((card, i) => ({ card, i }))
    .sort((a, b) => a.card.at - b.card.at || a.i - b.i)
    .map(({ card }) => card);
  const out: ChatRow[] = [];
  let next = 0;
  // A card goes before the first row that happened after it, and after every row before that.
  // Rows are walked in their own order, so a row out of time order never moves.
  for (const item of base) {
    while (next < sorted.length && sorted[next]!.at < item.at) out.push(sorted[next++]!);
    out.push(item);
  }
  while (next < sorted.length) out.push(sorted[next++]!);
  return out;
}

/** True while a row waits on the person to answer or act on it. */
export function rowAwaitsPerson(row: ChatRow): boolean {
  return row.kind === "chat_card" ? row.waitsSince !== null : itemAwaitsPerson(row);
}

/** When a row started to wait on the person (`-Infinity` when it does not wait). */
function waitsSince(row: ChatRow, brainWaits: readonly BrainWait[], now: number): number {
  if (row.kind === "chat_card") return row.waitsSince ?? -Infinity;
  if (row.kind === "message" && row.brainRunId && brainWaits.length > 0) {
    const matched = waitsForBrainRun(brainWaits, row.brainRunId);
    if (matched.length > 0) {
      let latest = row.at;
      for (const w of matched) {
        const at = seen(`brain_wait:${w.runId}/${w.waitId}`, now);
        if (at > latest) latest = at;
      }
      return latest;
    }
  }
  return itemAwaitsPerson(row) ? row.at : -Infinity;
}

export type WaitingRow = { id: string; since: number; onlyWhenAtBottom?: boolean };

/**
 * The rows waiting on the person and when each started to wait, oldest first (ties in thread
 * order). The chat brings a row into view when it newly appears here or waits again later: a
 * card arriving, or a run stopping to ask. A card that stops waiting never moves the view.
 */
export function waitingRows(
  rows: readonly ChatRow[],
  brainWaits: readonly BrainWait[] = [],
  now = Date.now(),
  pendingQuestionId?: string,
): WaitingRow[] {
  return rows
    .flatMap((row, index) => {
      const isPendingQuestion = row.kind === "message" && row.id === pendingQuestionId;
      const baseSince = waitsSince(row, brainWaits, now);
      const since = isPendingQuestion ? Math.max(row.at, baseSince) : baseSince;
      if (since <= -Infinity) return [];
      const onlyWhenAtBottom =
        !isPendingQuestion && row.kind === "message" && row.brainRunId ? true : undefined;
      return [{ id: row.id, since, index, ...(onlyWhenAtBottom ? { onlyWhenAtBottom } : {}) }];
    })
    .sort((a, b) => a.since - b.since || a.index - b.index)
    .map(({ id, since, onlyWhenAtBottom }) => ({ id, since, ...(onlyWhenAtBottom ? { onlyWhenAtBottom } : {}) }));
}
