/**
 * Settings → Storage: what Tamma keeps on this computer and how big each part is.
 *
 * The sizes come from `storage.report`, measured in the background and cached, so opening the
 * page never waits for a walk of big folders. Each section reports its own rows; a section
 * another store adds later (the context store) arrives the same way. A row that may be cleared
 * names its action; durable rows (the event store, kept artifacts, worktrees of running work)
 * name none and get no Clear button.
 */
import { arr, b, n, obj, s, sOrNull } from "../ipc/daemon-ops";
import { en, type MessageKey } from "../i18n/catalog.en";

export type SectionStatus = "measured" | "planned" | "unavailable";

export interface StorageRow {
  id: string;
  kind: string;
  /** A project, account or branch name the row is about. */
  label: string | null;
  /** Rows with the same group (a project) are shown together. */
  group: string | null;
  path: string | null;
  bytes: number;
  files: number;
  durable: boolean;
  /** The action a clear runs; `null` when the row is kept. */
  clearAction: string | null;
  note: string | null;
}

export interface EventFamily {
  family: string;
  events: number;
  bytes: number;
}

export interface EventStats {
  events: number;
  /** Events recorded in the last 7 and 30 days, and what they hold. */
  days7: { events: number; bytes: number };
  days30: { events: number; bytes: number };
  families: EventFamily[];
}

export interface StorageSection {
  id: string;
  status: SectionStatus;
  keptForever: boolean;
  bytes: number;
  rows: StorageRow[];
  /** The event store's counts; `null` for every other section. */
  events: EventStats | null;
  /** A planned section's fields (what it will show once it exists). */
  plannedFields: string[];
}

export interface StorageReport {
  measuredAt: string;
  tookMs: number;
  totalBytes: number;
  sections: StorageSection[];
}

export interface StorageState {
  report: StorageReport | null;
  measuring: boolean;
}

export interface ClearPlan {
  /** Names this preview: the clear sends it back, and only what the preview listed may go. */
  token: string;
  section: string;
  row: string;
  kind: string;
  action: string;
  paths: string[];
  /** Files Git ignores in a worktree (a local `.env`) that go with it. */
  ignored: string[];
  /** How many there are: `ignored` names the first of them. */
  ignoredTotal: number;
  /** The run a working copy belongs to ended without finishing. */
  unfinished: boolean;
  bytes: number;
  files: number;
}

export interface Cleared {
  bytesFreed: number;
  itemsRemoved: number;
  /** Items that couldn't be removed (they are still there). */
  itemsFailed: number;
}

const STATUSES: readonly SectionStatus[] = ["measured", "planned", "unavailable"];

function parseRow(raw: unknown): StorageRow[] {
  const v = obj(raw);
  const id = s(v["id"]);
  const kind = s(v["kind"]);
  if (!id || !kind) return [];
  const durable = b(v["durable"]);
  return [{
    id,
    kind,
    label: sOrNull(v["label"]),
    group: sOrNull(v["group"]),
    path: sOrNull(v["path"]),
    bytes: n(v["bytes"]),
    files: n(v["files"]),
    durable,
    // A kept row never offers a clear, whatever else it says.
    clearAction: durable ? null : sOrNull(v["clear_action"]),
    note: sOrNull(v["note"]),
  }];
}

function parseGrowth(raw: unknown): { events: number; bytes: number } {
  const v = obj(raw);
  return { events: n(v["events"]), bytes: n(v["payload_bytes"]) };
}

function parseEvents(raw: unknown): EventStats | null {
  const v = obj(raw);
  if (typeof v["events"] !== "number") return null;
  const growth = obj(v["growth"]);
  return {
    events: n(v["events"]),
    days7: parseGrowth(growth["days_7"]),
    days30: parseGrowth(growth["days_30"]),
    families: arr(v["families"]).flatMap((f): EventFamily[] => {
      const o = obj(f);
      const family = s(o["family"]);
      return family ? [{ family, events: n(o["events"]), bytes: n(o["payload_bytes"]) }] : [];
    }),
  };
}

function parseSection(raw: unknown): StorageSection[] {
  const v = obj(raw);
  const id = s(v["id"]);
  if (!id) return [];
  const status = STATUSES.find((x) => x === v["status"]) ?? "unavailable";
  const detail = obj(v["detail"]);
  return [{
    id,
    status,
    keptForever: b(v["kept_forever"]),
    bytes: n(v["bytes"]),
    rows: arr(v["rows"]).flatMap(parseRow),
    events: parseEvents(detail),
    plannedFields: arr(detail["fields"]).flatMap((f) => (typeof f === "string" && f ? [f] : [])),
  }];
}

/** Reads `storage.report` defensively: sections and rows without an id are dropped. */
export function parseStorageState(raw: unknown): StorageState {
  const v = obj(raw);
  const r = v["report"];
  const report: StorageReport | null =
    typeof r === "object" && r !== null
      ? {
          measuredAt: s(obj(r)["measured_at"]),
          tookMs: n(obj(r)["took_ms"]),
          totalBytes: n(obj(r)["total_bytes"]),
          sections: arr(obj(r)["sections"]).flatMap(parseSection),
        }
      : null;
  return { report, measuring: b(v["measuring"]) };
}

export function parseClearPlan(raw: unknown): ClearPlan {
  const v = obj(raw);
  return {
    token: s(v["token"]),
    section: s(v["section"]),
    row: s(v["row"]),
    kind: s(v["kind"]),
    action: s(v["action"]),
    paths: arr(v["paths"]).flatMap((p) => (typeof p === "string" && p ? [p] : [])),
    ignored: arr(v["ignored"]).flatMap((p) => (typeof p === "string" && p ? [p] : [])),
    ignoredTotal: n(v["ignored_total"]),
    unfinished: v["note"] === "run_unfinished",
    bytes: n(v["bytes"]),
    files: n(v["files"]),
  };
}

export function parseCleared(raw: unknown): Cleared {
  const v = obj(raw);
  return { bytesFreed: n(v["bytes_freed"]), itemsRemoved: n(v["items_removed"]), itemsFailed: n(v["items_failed"]) };
}

/** Rows in their report order, gathered under their group (rows without one come first). */
export function groupRows(rows: readonly StorageRow[]): { group: string | null; rows: StorageRow[] }[] {
  const groups = new Map<string | null, StorageRow[]>();
  for (const row of rows) {
    const list = groups.get(row.group);
    if (list) list.push(row);
    else groups.set(row.group, [row]);
  }
  return [...groups].map(([group, list]) => ({ group, rows: list }));
}

const isKey = (key: string): key is MessageKey => Object.hasOwn(en, key);

/** The catalogue key for `storage.<kind>.<id>`, or `null` for one a newer Tamma added. */
export function storageKey(kind: "section" | "about" | "kind" | "note" | "field", id: string): MessageKey | null {
  const key = `storage.${kind}.${id}`;
  return isKey(key) ? key : null;
}
