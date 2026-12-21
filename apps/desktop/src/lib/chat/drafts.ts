/**
 * Composer drafts kept across an app restart (#976 A), per project, in local storage.
 *
 * A stored draft is bounded by the same floors as a chat message: its text by the daemon's
 * 8,000-character limit, its pasted files by the attachment caps. What does not fit is cut,
 * never dropped silently: the draft records that it was cut and the message box says so.
 * Texts and files are stored apart, so typing never writes the files again. When storage is
 * full the texts are kept without their files, which is said the same way.
 */
import {
  MAX_PASTED_ATTACHMENTS,
  MAX_PASTED_ATTACHMENT_BYTES,
  MAX_PASTED_ATTACHMENTS_TOTAL_BYTES,
  utf8ByteLength,
  type DraftAttachment,
} from "./pasted-attachments";

export const DRAFTS_STORAGE_KEY = "tamma.desktop.drafts.v1";
export const DRAFT_FILES_STORAGE_KEY = "tamma.desktop.drafts.files.v1";
/** The daemon's limit for one message's text (`MAX_TEXT_CHARS`). */
export const MAX_DRAFT_CHARS = 8_000;

export interface StoredDraft {
  text: string;
  attachments: DraftAttachment[];
  /** Part of the draft did not fit the floors and was left out of the stored copy. */
  cut: boolean;
}

/** The draft as it can be stored: text and files within the floors, and whether any was cut. */
export function boundDraft(text: string, attachments: readonly DraftAttachment[]): StoredDraft {
  const chars = [...text];
  let cut = chars.length > MAX_DRAFT_CHARS;
  const kept: DraftAttachment[] = [];
  let total = 0;
  for (const a of attachments) {
    const bytes = utf8ByteLength(a.content);
    if (kept.length >= MAX_PASTED_ATTACHMENTS || bytes > MAX_PASTED_ATTACHMENT_BYTES || total + bytes > MAX_PASTED_ATTACHMENTS_TOTAL_BYTES) {
      cut = true;
      continue;
    }
    kept.push(a);
    total += bytes;
  }
  return { text: cut ? chars.slice(0, MAX_DRAFT_CHARS).join("") : text, attachments: kept, cut };
}

function isAttachment(raw: unknown): raw is DraftAttachment {
  if (typeof raw !== "object" || raw === null) return false;
  const r = raw as Record<string, unknown>;
  return typeof r["id"] === "string" && typeof r["name"] === "string" && typeof r["content"] === "string"
    && typeof r["mimeType"] === "string" && typeof r["sizeBytes"] === "number"
    && typeof r["lineCount"] === "number" && typeof r["preview"] === "string";
}

function stored(storage: Storage | null, key: string): Record<string, unknown> {
  try {
    const s = storage?.getItem(key);
    const raw: unknown = s ? JSON.parse(s) : null;
    return typeof raw === "object" && raw !== null && !Array.isArray(raw) ? (raw as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** The drafts stored by an earlier run, bounded again (storage is never trusted). */
export function loadDrafts(storage: Storage | null): Record<string, StoredDraft> {
  const files = stored(storage, DRAFT_FILES_STORAGE_KEY);
  const out: Record<string, StoredDraft> = {};
  for (const [project, value] of Object.entries(stored(storage, DRAFTS_STORAGE_KEY))) {
    if (typeof value !== "object" || value === null) continue;
    const v = value as Record<string, unknown>;
    const own = files[project];
    const bounded = boundDraft(typeof v["text"] === "string" ? v["text"] : "", Array.isArray(own) ? own.filter(isAttachment) : []);
    const cut = bounded.cut || v["cut"] === true;
    // A draft that was only a file storage had no room for still says so.
    if (bounded.text || bounded.attachments.length || cut) out[project] = { ...bounded, cut };
  }
  return out;
}

/**
 * Stores every draft there is; `files` says whether any pasted file changed since they were last
 * stored. Returns the projects whose draft could not all be kept (storage full or missing).
 */
export function saveDrafts(storage: Storage | null, drafts: Record<string, StoredDraft>, files: boolean): string[] {
  const all = Object.entries(drafts).filter(([, d]) => d.text || d.attachments.length || d.cut);
  const withFiles = all.filter(([, d]) => d.attachments.length);
  const write = (key: string, entries: [string, unknown][]): boolean => {
    try {
      if (!storage) return false;
      if (entries.length) storage.setItem(key, JSON.stringify(Object.fromEntries(entries)));
      else storage.removeItem(key);
      return true;
    } catch {
      return false;
    }
  };
  const writeTexts = (lost: boolean) =>
    write(DRAFTS_STORAGE_KEY, all.map(([p, d]) => [p, { text: d.text, cut: d.cut || (lost && d.attachments.length > 0) }]));
  let lost = files && !write(DRAFT_FILES_STORAGE_KEY, withFiles.map(([p, d]) => [p, d.attachments]));
  let kept = !lost && writeTexts(false);
  if (!kept) {
    // No room for everything: the words matter most, and no older files may come back.
    lost = true;
    write(DRAFT_FILES_STORAGE_KEY, []);
    kept = writeTexts(true);
  }
  return (kept ? (lost ? withFiles : []) : all).map(([p]) => p);
}
