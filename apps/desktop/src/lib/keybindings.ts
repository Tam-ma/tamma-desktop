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
  return null;
}

export const SHORTCUT_LABELS: Record<ShortcutAction, string> = {
  toggleLeft: "⌘B",
  toggleRight: "⌘⇧B",
  toggleDock: "⌘J",
  toggleZen: "⌘\\",
  openPalette: "⌘K",
  cycleRegion: "F6",
  cycleRegionBack: "⇧F6",
};
