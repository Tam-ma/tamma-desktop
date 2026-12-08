/**
 * Per-action custom levels (per-document dial / acceptor overrides and per-action or
 * per-group levels) were removed. Tamma drops any saved ones when it starts and records
 * when (`custom_levels_removed_at` on `governance.dial.get`); Desktop shows a notice until the
 * person dismisses it.
 */
import type { ActionClassThreshold } from "../ipc/types";
import { safeLocalStorage } from "./storage";

const DISMISSED_KEY = "tamma.customLevelsRemovedNotice";
type NoticeStorage = Pick<Storage, "getItem" | "setItem">;

/**
 * Whether the notice for this removal should show: Tamma reported a removal and the person
 * has not dismissed it. It stays until dismissed (remembered across restarts).
 */
export function customLevelsNoticePending(removedAt: string | null, storage: NoticeStorage | null = safeLocalStorage()): boolean {
  if (!removedAt) return false;
  try {
    return storage?.getItem(DISMISSED_KEY) !== removedAt;
  } catch {
    return true;
  }
}

/** The person dismissed the notice for this removal. */
export function dismissCustomLevelsNotice(removedAt: string, storage: NoticeStorage | null = safeLocalStorage()): void {
  try {
    storage?.setItem(DISMISSED_KEY, removedAt);
  } catch {
    // Storage blocked: the notice hides for this session only.
  }
}

/**
 * The built-in level of each action from `governance.dial.get` (`built_in_levels`), for
 * Settings → Automation → Autonomy. `at: null` means the action always asks a person. Actions that can never wait
 * for a person and never run on their own are left out.
 */
export function builtInLevels(raw: unknown): ActionClassThreshold[] {
  if (!Array.isArray(raw)) return [];
  const out: ActionClassThreshold[] = [];
  for (const row of raw) {
    if (!row || typeof row !== "object") continue;
    const r = row as Record<string, unknown>;
    const key = typeof r["key"] === "string" ? r["key"] : null;
    const label = typeof r["label"] === "string" ? r["label"] : null;
    const level = typeof r["level"] === "number" && Number.isInteger(r["level"]) ? r["level"] : null;
    if (!key || !label) continue;
    if (level === null && r["escalatable"] === false) continue;
    out.push({ actionClass: key, label, at: level, kind: r["kind"] === "document" ? "document" : "action" });
  }
  return out;
}
