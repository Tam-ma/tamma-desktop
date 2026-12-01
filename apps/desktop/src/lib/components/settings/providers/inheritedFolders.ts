/**
 * Tool account-folder variables (such as CLAUDE_CONFIG_DIR) that Tamma was opened with. Tamma
 * ignores them so "Normal sign-in" always means the tool's default folder; Settings tells the
 * user once and offers to add the folder as its own account.
 */
import { invoke, isTauri } from "@tauri-apps/api/core";

export interface InheritedFolder {
  readonly variable: string;
  /** The inherited folder, home shown as `~`. */
  readonly folder: string;
  /** The tool's default folder, home shown as `~`, when it has one. */
  readonly defaultFolder: string | null;
}

const SEEN_KEY = "tamma.desktop.inheritedFolderNotice.v1";

function seenKeys(): string[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(SEEN_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((k): k is string => typeof k === "string") : [];
  } catch {
    return [];
  }
}

const keyOf = (f: InheritedFolder) => `${f.variable}=${f.folder}`;

/** Remember that the notice for this folder was shown and handled. */
export function markInheritedFolderSeen(folder: InheritedFolder): void {
  try {
    localStorage.setItem(SEEN_KEY, JSON.stringify([...new Set([...seenKeys(), keyOf(folder)])]));
  } catch {
    // The notice simply shows again next time.
  }
}

/** Inherited folders the user hasn't been told about yet. */
export async function loadInheritedFolders(): Promise<InheritedFolder[]> {
  if (!isTauri()) return [];
  try {
    const raw = await invoke<unknown>("inherited_account_folders");
    if (!Array.isArray(raw)) return [];
    const seen = new Set(seenKeys());
    return raw
      .filter((r): r is { variable: string; folder: string; default_folder?: string | null } =>
        !!r && typeof r.variable === "string" && typeof r.folder === "string")
      .map((r) => ({ variable: r.variable, folder: r.folder, defaultFolder: typeof r.default_folder === "string" ? r.default_folder : null }))
      .filter((f) => !seen.has(keyOf(f)));
  } catch (e) {
    console.warn("[providers] could not read the launch environment", e);
    return [];
  }
}
