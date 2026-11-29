/**
 * Locked 4-zone keybindings (DESKTOP-UI-UX-DESIGN §2/§13). Pure so it can be
 * unit-tested; `⌘` maps to Ctrl on Windows/Linux.
 */
export type ShortcutAction =
  | "toggleLeft" // ⌘B   — Left Nav, collapses fully to 0 px
  | "toggleRight" // ⌘⇧B — Right preview/Lawh pane
  | "toggleDock" // ⌘J   — Bottom sub-thread dock
  | "toggleZen" // ⌘\   — Zen Focus (hide left + right + bottom)
  | "openPalette" // ⌘K   — Command palette
  | "openUsage" // ⌘U   — Usage & Limits
  | "cycleRegion" // F6
  | "cycleRegionBack"; // ⇧F6

export interface KeyLike {
  key: string;
  code?: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
}

export function isMacPlatform(platform: string): boolean {
  return /mac|darwin|iphone|ipad/i.test(platform);
}

export function resolveShortcut(e: KeyLike, isMac: boolean): ShortcutAction | null {
  if (e.key === "F6" && !e.metaKey && !e.ctrlKey && !e.altKey) {
    return e.shiftKey ? "cycleRegionBack" : "cycleRegion";
  }
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (!mod || e.altKey) return null;
  const key = e.key.toLowerCase();
  if (key === "b" || e.code === "KeyB") return e.shiftKey ? "toggleRight" : "toggleLeft";
  if (e.shiftKey) return null;
  if (key === "j" || e.code === "KeyJ") return "toggleDock";
  if (key === "\\" || e.code === "Backslash") return "toggleZen";
  if (key === "k" || e.code === "KeyK") return "openPalette";
  if (key === "u" || e.code === "KeyU") return "openUsage";
  return null;
}

export const SHORTCUT_LABELS: Record<ShortcutAction, string> = {
  toggleLeft: "⌘B",
  toggleRight: "⌘⇧B",
  toggleDock: "⌘J",
  toggleZen: "⌘\\",
  openPalette: "⌘K",
  openUsage: "⌘U",
  cycleRegion: "F6",
  cycleRegionBack: "⇧F6",
};

export type UsageRangeShortcut = "24h" | "7d" | "30d" | "90d";

/**
 * Shortcuts that apply only while the Usage & Limits view is open and focus is
 * not in a text field: `U` / `L` switch tabs, `⌘⇧1…4` pick the range.
 */
export function resolveUsageShortcut(e: KeyLike, isMac: boolean): { tab: "usage" | "limits" } | { range: UsageRangeShortcut } | null {
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (mod && e.shiftKey && !e.altKey) {
    const digit = e.code?.startsWith("Digit") ? e.code.slice(5) : e.key;
    const ranges: Record<string, UsageRangeShortcut> = { "1": "24h", "2": "7d", "3": "30d", "4": "90d", "!": "24h", "@": "7d", "#": "30d", $: "90d" };
    return ranges[digit] ? { range: ranges[digit] } : null;
  }
  if (e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return null;
  const k = e.key.toLowerCase();
  if (k === "u") return { tab: "usage" };
  if (k === "l") return { tab: "limits" };
  return null;
}
