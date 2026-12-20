/**
 * Composer drafts kept across an app restart (#976 A), per project, in local storage.
 *
 * A stored draft is bounded by the same floors as a chat message: its text by the daemon's
 * 8,000-character limit, its pasted files by the attachment caps. What does not fit is cut,
 * never dropped silently: the draft records that it was cut and the message box says so.
 * When storage is full the text alone is kept.
 */
import {
  MAX_PASTED_ATTACHMENTS,
  MAX_PASTED_ATTACHMENT_BYTES,
  MAX_PASTED_ATTACHMENTS_TOTAL_BYTES,
  utf8ByteLength,
  type DraftAttachment,
} from "./pasted-attachments";

export const DRAFTS_STORAGE_KEY = "tamma.desktop.drafts.v1";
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

/** The drafts stored by an earlier run, bounded again (storage is never trusted). */
export function loadDrafts(storage: Storage | null): Record<string, StoredDraft> {
  let raw: unknown = null;
  try {
    const s = storage?.getItem(DRAFTS_STORAGE_KEY);
    raw = s ? JSON.parse(s) : null;
  } catch {
    return {};
  }
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return {};
  const out: Record<string, StoredDraft> = {};
  for (const [project, value] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof value !== "object" || value === null) continue;
    const v = value as Record<string, unknown>;
    const text = typeof v["text"] === "string" ? v["text"] : "";
    const files = Array.isArray(v["attachments"]) ? v["attachments"].filter(isAttachment) : [];
    const bounded = boundDraft(text, files);
    if (!bounded.text && bounded.attachments.length === 0) continue;
    out[project] = { ...bounded, cut: bounded.cut || v["cut"] === true };
  }
  return out;
}

/** Stores every non-empty draft. When storage is full, the text alone is kept. */
export function saveDrafts(storage: Storage | null, drafts: Record<string, StoredDraft>): void {
  if (!storage) return;
  const nonEmpty = Object.entries(drafts).filter(([, d]) => d.text || d.attachments.length);
  const write = (value: Record<string, StoredDraft>) => {
    if (Object.keys(value).length) storage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(value));
    else storage.removeItem(DRAFTS_STORAGE_KEY);
  };
  try {
    write(Object.fromEntries(nonEmpty));
  } catch {
    try {
      write(Object.fromEntries(nonEmpty
        .filter(([, d]) => d.text)
        .map(([p, d]) => [p, { text: d.text, attachments: [], cut: d.cut || d.attachments.length > 0 }])));
    } catch {
      // Storage is unavailable: the drafts still live in memory until the app closes.
    }
  }
}
