/**
 * Workflows & turn diffs (UX §3.2): live workflow stages, bookmarks, PR/CI
 * check status, and the turn-scoped diff reader.
 *
 * - The live state pill re-keys only when the state changes (no perpetual
 *   animation).
 * - Diffs render summary-first; hunks are fetched per file on expand, in
 *   bounded pages (≤ 256 KiB, well under the relay's 1 MiB frame cap) —
 *   never a whole workflow diff eagerly.
 * - Stop is a live-only, receipted command with a confirmation that states
 *   its effect ("worktree is kept; resume is supported").
 */

import { control, type Control } from "../a11y/controls";
import type { CommandClient } from "../commands/client";
import type { CommandReceipt } from "../commands/kinds";
import type { DiffHunk, HunkPage, MobileCache, StageStatus, TurnDiff, WorkflowState, WorkflowSummary } from "../contracts/model";
import { formatAge } from "../core/time";

export const MAX_HUNK_PAGE_BYTES = 256 * 1024;

const STATE_META: Readonly<Record<WorkflowState, { readonly label: string; readonly icon: string; readonly token: string }>> = {
  running: { label: "running", icon: "●", token: "stateRunning" },
  suspended: { label: "suspended", icon: "⏸", token: "stateSuspended" },
  "waiting-input": { label: "waiting for input", icon: "◔", token: "stateWaitingInput" },
  escalated: { label: "escalated", icon: "⚠", token: "stateEscalated" },
  done: { label: "done", icon: "✓", token: "stateDone" },
  error: { label: "error", icon: "✗", token: "stateError" },
};

const STAGE_ICON: Readonly<Record<StageStatus, string>> = { pending: "○", active: "◐", done: "●", failed: "✗", skipped: "–" };

export interface StatePillVM {
  readonly label: string;
  readonly icon: string;
  readonly colorToken: string;
  /** Changes only when the state changes — the only time the pill may blink. */
  readonly animationKey: string;
}

export interface PrStatusVM {
  readonly label: string;
  readonly status: "pending" | "green" | "failed";
}

export interface WorkflowCardVM {
  readonly key: string;
  readonly title: string;
  readonly pill: StatePillVM;
  readonly phaseLine: string;
  readonly providerChain: string;
  readonly stages: readonly { readonly key: string; readonly label: string; readonly icon: string; readonly status: StageStatus }[];
  readonly pr: PrStatusVM | null;
  readonly bookmarkCount: number;
  readonly accessibilityLabel: string;
  readonly open: Control;
}

export function statePill(w: WorkflowSummary): StatePillVM {
  const meta = STATE_META[w.state];
  return { label: meta.label, icon: meta.icon, colorToken: meta.token, animationKey: `${w.id}:${w.state}` };
}

export function prStatus(w: WorkflowSummary): PrStatusVM | null {
  if (!w.pr) return null;
  const failed = w.pr.checks.filter((c) => c.status === "fail");
  if (failed.length > 0) return { label: `✗ PR #${w.pr.number} failed: ${failed.map((c) => c.name).join(", ")}`, status: "failed" };
  if (w.pr.checks.some((c) => c.status === "pending") || w.pr.checks.length === 0) {
    return { label: `PR #${w.pr.number} · checks running`, status: "pending" };
  }
  return { label: `✓ PR #${w.pr.number} checks green`, status: "green" };
}

export function buildWorkflowCards(cache: MobileCache, bookmarks: ReadonlySet<string>, nowMs: number): readonly WorkflowCardVM[] {
  return cache.workflows.map((w) => {
    const pill = statePill(w);
    const progress = w.progressPercent === null ? "progress unknown" : `${w.progressPercent}%`;
    const pr = prStatus(w);
    return {
      key: w.id,
      title: w.title,
      pill,
      phaseLine: `${pill.label} · ${w.phase} · ${progress} · ${formatAge(w.updatedAt, nowMs)}`,
      providerChain: `${w.providerChain.join(" → ")}${w.failovers > 0 ? `  ⇄ ${w.failovers}` : ""}`,
      stages: w.stages.map((s) => ({ key: s.id, label: s.name, icon: STAGE_ICON[s.status], status: s.status })),
      pr,
      bookmarkCount: w.turnIds.filter((t) => bookmarks.has(`${w.id}/${t}`)).length,
      accessibilityLabel: `workflow ${w.title}, ${pill.label}, ${w.phase}, ${progress}${pr ? `, ${pr.label}` : ""}`,
      open: control(`workflow:${w.id}:open`, "button", `Open workflow ${w.title}`),
    };
  });
}

// ---------------------------------------------------------------------------
// Turn diff reader
// ---------------------------------------------------------------------------

export interface DiffLineVM {
  readonly key: string;
  readonly kind: "add" | "del" | "ctx";
  readonly gutter: string;
  readonly text: string;
}

export interface DiffFileVM {
  readonly key: string;
  readonly path: string;
  readonly stat: string;
  readonly barAdd: number;
  readonly barDel: number;
  readonly expanded: boolean;
  readonly loading: boolean;
  readonly error: string | null;
  readonly hunks: readonly { readonly key: string; readonly header: string; readonly lines: readonly DiffLineVM[] }[];
  readonly hasMore: boolean;
  readonly toggle: Control;
  readonly loadMore: Control | null;
}

export interface DiffReaderVM {
  readonly title: string;
  readonly totals: string;
  readonly files: readonly DiffFileVM[];
  readonly bookmark: Control;
  readonly prevFile: Control;
  readonly nextFile: Control;
  readonly allControls: readonly Control[];
}

export interface DiffFileState {
  readonly expanded: boolean;
  readonly loading: boolean;
  readonly error: string | null;
  readonly pages: readonly HunkPage[];
}

function linesVM(fileId: string, hunkIndex: number, hunk: DiffHunk): DiffLineVM[] {
  return hunk.lines.map((l, i) => ({
    key: `${fileId}:${hunkIndex}:${i}`,
    kind: l.kind,
    gutter: `${l.oldNo ?? ""}`.padStart(4) + " " + `${l.newNo ?? ""}`.padStart(4) + " " + (l.kind === "add" ? "+" : l.kind === "del" ? "−" : " "),
    text: l.text,
  }));
}

export function buildDiffReaderVM(
  diff: TurnDiff,
  files: ReadonlyMap<string, DiffFileState>,
  focusedIndex: number,
  bookmarked: boolean,
): DiffReaderVM {
  const max = Math.max(1, ...diff.files.map((f) => f.additions + f.deletions));
  const fileVMs = diff.files.map((f): DiffFileVM => {
    const st = files.get(f.fileId);
    const pages = st?.pages ?? [];
    const hunks = pages.flatMap((p) => p.hunks).map((h, i) => ({ key: `${f.fileId}:${i}`, header: h.header, lines: linesVM(f.fileId, i, h) }));
    const hasMore = pages.length > 0 && pages[pages.length - 1]?.nextCursor !== null;
    const expanded = st?.expanded ?? false;
    return {
      key: f.fileId,
      path: f.path,
      stat: `+${f.additions} −${f.deletions}`,
      barAdd: Math.round((f.additions / max) * 5),
      barDel: Math.round((f.deletions / max) * 5),
      expanded,
      loading: st?.loading ?? false,
      error: st?.error ?? null,
      hunks: expanded ? hunks : [],
      hasMore,
      toggle: control(`diff:${f.fileId}:toggle`, "button", `${expanded ? "Collapse" : "Expand"} ${f.path}, ${f.additions} added, ${f.deletions} removed`, { selected: expanded }),
      loadMore: expanded && hasMore ? control(`diff:${f.fileId}:more`, "button", `Load more hunks for ${f.path}`, { disabledReason: st?.loading ? "loading" : null }) : null,
    };
  });
  const add = diff.files.reduce((s, f) => s + f.additions, 0);
  const del = diff.files.reduce((s, f) => s + f.deletions, 0);
  const bookmark = control(`turn:${diff.workflowId}/${diff.turnId}:bookmark`, "togglebutton", bookmarked ? `Remove bookmark from ${diff.turnLabel}` : `Bookmark ${diff.turnLabel}`, { selected: bookmarked });
  const prevFile = control("diff:prev", "button", "Previous file", { disabledReason: focusedIndex <= 0 ? "first file" : null });
  const nextFile = control("diff:next", "button", "Next file", { disabledReason: focusedIndex >= diff.files.length - 1 ? "last file" : null });
  return {
    title: `${diff.turnLabel} · ${diff.files.length} file${diff.files.length === 1 ? "" : "s"}`,
    totals: `+${add} −${del}`,
    files: fileVMs,
    bookmark,
    prevFile,
    nextFile,
    allControls: [bookmark, prevFile, nextFile, ...fileVMs.flatMap((f) => [f.toggle, ...(f.loadMore ? [f.loadMore] : [])])],
  };
}

export interface HunkChannel {
  fetchHunks(request: { readonly workflowId: string; readonly turnId: string; readonly fileId: string; readonly cursor: string | null; readonly maxBytes: number }): Promise<HunkPage>;
}

/** Lazily pages hunks for expanded files only; refuses oversize pages honestly. */
export class DiffLoader {
  readonly #channel: HunkChannel;
  readonly #diff: TurnDiff;
  #files = new Map<string, DiffFileState>();
  readonly requests: { fileId: string; cursor: string | null; maxBytes: number }[] = [];

  constructor(diff: TurnDiff, channel: HunkChannel) {
    this.#diff = diff;
    this.#channel = channel;
  }

  get files(): ReadonlyMap<string, DiffFileState> {
    return this.#files;
  }

  async toggle(fileId: string): Promise<void> {
    const st = this.#files.get(fileId) ?? { expanded: false, loading: false, error: null, pages: [] };
    if (st.expanded) {
      this.#set(fileId, { ...st, expanded: false });
      return;
    }
    this.#set(fileId, { ...st, expanded: true });
    if (st.pages.length === 0) await this.loadMore(fileId);
  }

  async loadMore(fileId: string): Promise<void> {
    const st = this.#files.get(fileId) ?? { expanded: true, loading: false, error: null, pages: [] };
    if (st.loading) return;
    const last = st.pages[st.pages.length - 1];
    if (last && last.nextCursor === null) return;
    const cursor = last?.nextCursor ?? null;
    this.#set(fileId, { ...st, loading: true, error: null });
    this.requests.push({ fileId, cursor, maxBytes: MAX_HUNK_PAGE_BYTES });
    try {
      const page = await this.#channel.fetchHunks({ workflowId: this.#diff.workflowId, turnId: this.#diff.turnId, fileId, cursor, maxBytes: MAX_HUNK_PAGE_BYTES });
      if (page.bytes > MAX_HUNK_PAGE_BYTES) throw new Error(`hunk page of ${page.bytes} bytes exceeds the ${MAX_HUNK_PAGE_BYTES}-byte bound`);
      const cur = this.#files.get(fileId) ?? st;
      this.#set(fileId, { ...cur, loading: false, pages: [...cur.pages, page] });
    } catch (error) {
      const cur = this.#files.get(fileId) ?? st;
      this.#set(fileId, { ...cur, loading: false, error: error instanceof Error ? error.message : "could not load hunks" });
    }
  }

  #set(fileId: string, state: DiffFileState): void {
    const next = new Map(this.#files);
    next.set(fileId, state);
    this.#files = next;
  }
}

// ---------------------------------------------------------------------------
// Remote stop (friction set)
// ---------------------------------------------------------------------------

export function stopConfirmation(w: WorkflowSummary): { readonly title: string; readonly body: string; readonly confirm: Control; readonly cancel: Control } {
  return {
    title: `Stop ${w.title}?`,
    body: "Worktree is kept; resume is supported. The workstation reports the result — nothing is assumed stopped until it does.",
    confirm: control(`workflow:${w.id}:stop:confirm`, "button", `Confirm stop of ${w.title}`, { destructive: true }),
    cancel: control(`workflow:${w.id}:stop:cancel`, "button", "Keep running"),
  };
}

export type StopResult = { readonly kind: "receipt"; readonly receipt: CommandReceipt } | { readonly kind: "unreachable"; readonly reason: string };

export async function stopWorkflow(commands: CommandClient, workflowId: string, online: boolean): Promise<StopResult> {
  if (!online) return { kind: "unreachable", reason: "workstation unreachable — stop was not sent" };
  const outcome = await commands.send(commands.build("workflow.stop", { workflowId }));
  if (outcome.kind === "receipt") return { kind: "receipt", receipt: outcome.receipt };
  return { kind: "unreachable", reason: outcome.kind === "unreachable" ? `workstation unreachable — ${outcome.reason}` : "held by relay" };
}
