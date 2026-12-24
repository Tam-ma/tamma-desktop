/**
 * D5-4 turn-scoped diff reader over `worktree.diff` pages.
 *
 * tammad pages a checkpoint's diff by rows with a `{file, hunk, row}` cursor,
 * so a file — or even a hunk — can continue on the next page. `mergeDiffPage`
 * folds pages into one summary-first model: the file list (status, +/−,
 * binary/too-large flags) renders before any hunk body.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull, type DiffCursorWire } from "../ipc/daemon-ops";
import { i18n } from "../i18n/i18n.svelte";

export type FileStatus = "added" | "modified" | "deleted" | "renamed" | "copied" | "type_changed" | "unknown";
export type RowKind = "context" | "add" | "delete" | "no_newline";

export interface DiffRowView {
  kind: RowKind;
  oldNo: number | null;
  newNo: number | null;
  text: string;
}

export interface HunkView {
  index: number;
  header: string;
  complete: boolean;
  rows: DiffRowView[];
}

export interface FileView {
  key: string;
  segment: number;
  path: string;
  oldPath: string | null;
  status: FileStatus;
  binary: boolean;
  tooLarge: boolean;
  truncated: boolean;
  hunks: HunkView[];
  additions: number;
  deletions: number;
}

export interface DiffModel {
  checkpointId: string;
  attribution: { clean: boolean; reasons: string[] };
  totalFiles: number;
  files: FileView[];
  nextCursor: DiffCursorWire | null;
  pages: number;
}

const STATUSES: readonly FileStatus[] = ["added", "modified", "deleted", "renamed", "copied", "type_changed", "unknown"];
const KINDS: readonly RowKind[] = ["context", "add", "delete", "no_newline"];

export const STATUS_LETTER: Record<FileStatus, string> = {
  added: "A",
  modified: "M",
  deleted: "D",
  renamed: "R",
  copied: "C",
  type_changed: "T",
  unknown: "?",
};

export function emptyDiff(checkpointId = ""): DiffModel {
  return { checkpointId, attribution: { clean: true, reasons: [] }, totalFiles: 0, files: [], nextCursor: null, pages: 0 };
}

function count(f: FileView): void {
  let add = 0;
  let del = 0;
  for (const h of f.hunks) for (const r of h.rows) r.kind === "add" ? add++ : r.kind === "delete" ? del++ : 0;
  f.additions = add;
  f.deletions = del;
}

/** Fold one `worktree.diff` page into the accumulated model (pure; returns a new model). */
export function mergeDiffPage(acc: DiffModel, raw: unknown): DiffModel {
  const page = obj(raw);
  const attribution = obj(page["attribution"]);
  const next: DiffModel = {
    checkpointId: s(page["checkpoint_id"]) || acc.checkpointId,
    attribution: { clean: s(attribution["status"], "clean") === "clean", reasons: arr(attribution["reasons"]).map((r) => s(r)).filter(Boolean) },
    totalFiles: n(page["total_files"], acc.totalFiles),
    files: acc.files.map((f) => ({ ...f, hunks: f.hunks.map((h) => ({ ...h, rows: h.rows.slice() })) })),
    nextCursor: null,
    pages: acc.pages + 1,
  };
  for (const rawFile of arr(page["files"])) {
    const fo = obj(rawFile);
    const path = s(fo["path"]);
    if (!path) continue;
    const segment = n(fo["segment"]);
    const key = `${segment}:${path}`;
    let file = next.files.find((f) => f.key === key);
    if (!file) {
      const st = s(fo["status"]) as FileStatus;
      file = {
        key,
        segment,
        path,
        oldPath: sOrNull(fo["old_path"]),
        status: STATUSES.includes(st) ? st : "unknown",
        binary: b(fo["binary"]),
        tooLarge: b(fo["too_large"]),
        truncated: b(fo["truncated"]),
        hunks: [],
        additions: 0,
        deletions: 0,
      };
      next.files.push(file);
    }
    for (const rawHunk of arr(fo["hunks"])) {
      const ho = obj(rawHunk);
      const index = n(ho["index"]);
      const rows = arr(ho["rows"]).map((r): DiffRowView => {
        const ro = obj(r);
        const kind = s(ro["kind"]) as RowKind;
        return { kind: KINDS.includes(kind) ? kind : "context", oldNo: nOrNull(ro["old_line"]), newNo: nOrNull(ro["new_line"]), text: s(ro["text"]) };
      });
      const existing = file.hunks.find((h) => h.index === index);
      if (existing) {
        existing.rows.push(...rows);
        existing.complete = b(ho["complete"]);
      } else {
        const header = `@@ -${n(ho["old_start"])},${n(ho["old_lines"])} +${n(ho["new_start"])},${n(ho["new_lines"])} @@${s(ho["section"]) ? ` ${s(ho["section"])}` : ""}`;
        file.hunks.push({ index, header, complete: b(ho["complete"]), rows });
      }
    }
    count(file);
  }
  const cur = page["next_cursor"];
  if (cur && typeof cur === "object") {
    const c = obj(cur);
    next.nextCursor = { file: n(c["file"]), hunk: n(c["hunk"]), row: n(c["row"]) };
  }
  return next;
}

export function diffTotals(m: DiffModel): { additions: number; deletions: number } {
  return m.files.reduce((t, f) => ({ additions: t.additions + f.additions, deletions: t.deletions + f.deletions }), { additions: 0, deletions: 0 });
}

/** Flatten for the virtualized reader; rows keyed by stable ids. */
export type ReaderRow =
  | { id: string; kind: "file"; file: FileView }
  | { id: string; kind: "hunk"; file: FileView; hunk: HunkView }
  | { id: string; kind: "row"; row: DiffRowView }
  | { id: string; kind: "note"; text: string };

export function readerRows(m: DiffModel, only: string | null): ReaderRow[] {
  const out: ReaderRow[] = [];
  for (const f of m.files) {
    if (only && f.key !== only) continue;
    out.push({ id: `f:${f.key}`, kind: "file", file: f });
    if (f.binary || f.tooLarge) {
      out.push({ id: `n:${f.key}`, kind: "note", text: f.binary ? i18n.t("diff.binary") : i18n.t("diff.tooLarge") });
      continue;
    }
    for (const h of f.hunks) {
      out.push({ id: `h:${f.key}:${h.index}`, kind: "hunk", file: f, hunk: h });
      h.rows.forEach((r, i) => out.push({ id: `r:${f.key}:${h.index}:${i}`, kind: "row", row: r }));
    }
    if (f.truncated) out.push({ id: `t:${f.key}`, kind: "note", text: i18n.t("diff.truncated") });
  }
  return out;
}
