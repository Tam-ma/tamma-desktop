/**
 * Locked 4-zone keybindings (DESKTOP-UI-UX-DESIGN §2/§13). Pure so it can be
 * unit-tested; `⌘` maps to Ctrl on Windows/Linux.
 */
import { en } from "./i18n/catalog.en";

export type ShortcutAction =
  | "addProject"
  | "openSettings"
  | "quit"
  | "openFileMenu"
  | "toggleLeft" // ⌘B   — Left Nav, collapses fully to 0 px
  | "toggleRight" // ⌘⇧B — Right preview/Lawh pane
  | "toggleDock" // ⌘J   — Bottom sub-thread dock
  | "toggleZen" // ⌘\   — Zen Focus (hide left + right + bottom)
  | "openPalette" // ⌘K   — Command palette
  | "openUsage" // ⌘U   — Usage & Limits
  | "openDial" // ⌘L   — Autonomy Dial popover (status bar)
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
  const chord = chordFromEvent(e, isMac);
  return SHORTCUT_ACTIONS.find(action => (action !== "openFileMenu" || !isMac) && DEFAULT_BINDINGS[action] === chord) ?? null;
}

export const SHORTCUT_LABELS: Record<ShortcutAction, string> = {
  addProject: "⌘O",
  openSettings: "⌘,",
  quit: "⌘Q",
  openFileMenu: "Alt+F",
  toggleLeft: "⌘B",
  toggleRight: "⌘⇧B",
  toggleDock: "⌘J",
  toggleZen: "⌘\\",
  openPalette: "⌘K",
  openUsage: "⌘U",
  openDial: "⌘L",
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

// ---------------------------------------------------------------------------
// Rebindable registry (D5-6): user overrides persisted locally, conflict
// detection, reset to defaults. Chords are platform-neutral strings such as
// `Mod+Shift+B` where `Mod` is ⌘ on macOS and Ctrl elsewhere.
// ---------------------------------------------------------------------------

export const KEYBINDINGS_STORAGE_KEY = "tamma.desktop.keybindings.v1";

export const SHORTCUT_ACTIONS: readonly ShortcutAction[] = [
  "openPalette",
  "toggleLeft",
  "toggleRight",
  "toggleDock",
  "toggleZen",
  "openUsage",
  "openDial",
  "cycleRegion",
  "cycleRegionBack",
  "addProject",
  "openSettings",
  "quit",
  "openFileMenu",
];

export const SHORTCUT_TITLES: Record<ShortcutAction, string> = {
  addProject: en["project.add"],
  openSettings: en["menu.settings"],
  quit: en["menu.quit"],
  openFileMenu: en["menu.file"],
  openPalette: "Open command palette",
  toggleLeft: "Toggle left navigation",
  toggleRight: "Toggle right inspector",
  toggleDock: "Toggle bottom dock",
  toggleZen: "Zen focus",
  openUsage: "Usage & Limits",
  openDial: "Autonomy Dial",
  cycleRegion: "Next landmark region",
  cycleRegionBack: "Previous landmark region",
};

export const DEFAULT_BINDINGS: Readonly<Record<ShortcutAction, string>> = {
  addProject: "Mod+O",
  openSettings: "Mod+,",
  quit: "Mod+Q",
  openFileMenu: "Alt+F",
  openPalette: "Mod+K",
  toggleLeft: "Mod+B",
  toggleRight: "Mod+Shift+B",
  toggleDock: "Mod+J",
  toggleZen: "Mod+\\",
  openUsage: "Mod+U",
  openDial: "Mod+L",
  cycleRegion: "F6",
  cycleRegionBack: "Shift+F6",
};

const MODIFIER_ORDER = ["Mod", "Ctrl", "Alt", "Shift"] as const;
type Modifier = (typeof MODIFIER_ORDER)[number];

/** Keys that may be bound without a modifier (function keys only, so typing never triggers). */
function isBareAllowed(key: string): boolean {
  return /^F([1-9]|1[0-2])$/.test(key);
}

function normalizeKeyName(key: string): string | null {
  if (key.length === 1) return key === " " ? "Space" : key.toUpperCase();
  const named: Record<string, string> = { escape: "Escape", esc: "Escape", enter: "Enter", tab: "Tab", space: "Space", backspace: "Backspace", arrowup: "ArrowUp", arrowdown: "ArrowDown", arrowleft: "ArrowLeft", arrowright: "ArrowRight" };
  const lower = key.toLowerCase();
  if (named[lower]) return named[lower];
  if (/^f([1-9]|1[0-2])$/i.test(key)) return key.toUpperCase();
  return null;
}

/** Canonical form of a chord string, or `null` when it is not a valid binding. */
export function normalizeChord(raw: string): string | null {
  const parts = raw.split("+").map((p) => p.trim());
  // `Mod+\+` style chords: a trailing empty segment means the `+` key itself.
  if (raw.endsWith("++")) parts.splice(parts.length - 2, 2, "+");
  if (parts.length === 0 || parts.some((p) => p === "")) return null;
  const mods = new Set<Modifier>();
  let key: string | null = null;
  for (const p of parts) {
    const m = MODIFIER_ORDER.find((x) => x.toLowerCase() === p.toLowerCase() || (x === "Mod" && ["cmd", "meta", "⌘"].includes(p.toLowerCase())));
    if (m) {
      if (mods.has(m)) return null;
      mods.add(m);
      continue;
    }
    if (key !== null) return null;
    key = normalizeKeyName(p);
    if (key === null) return null;
  }
  if (key === null) return null;
  if (mods.size === 0 && !isBareAllowed(key)) return null;
  if (mods.size === 1 && mods.has("Shift") && !isBareAllowed(key)) return null;
  return [...MODIFIER_ORDER.filter((m) => mods.has(m)), key].join("+");
}

/** Chord string for a keyboard event (`null` for lone modifier presses). */
export function chordFromEvent(e: KeyLike, isMac: boolean): string | null {
  if (["Shift", "Control", "Alt", "Meta"].includes(e.key)) return null;
  const parts: string[] = [];
  const mod = isMac ? e.metaKey : e.ctrlKey;
  if (mod) parts.push("Mod");
  if (isMac && e.ctrlKey) parts.push("Ctrl");
  if (!isMac && e.metaKey) return null; // the Windows key is never ours
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  let key = e.key;
  if (e.code?.startsWith("Key")) key = e.code.slice(3);
  else if (e.code?.startsWith("Digit")) key = e.code.slice(5);
  else if (e.code === "Backslash") key = "\\";
  else if (e.code === "Comma") key = ",";
  const name = normalizeKeyName(key);
  if (!name) return null;
  return normalizeChord([...parts, name].join("+"));
}

/** Human label for a chord on this platform (`Mod+Shift+B` → `⌘⇧B` / `Ctrl+Shift+B`). */
export function chordLabel(chord: string, isMac: boolean): string {
  if (!isMac) return chord.replace("Mod", "Ctrl");
  const glyph: Record<string, string> = { Mod: "⌘", Ctrl: "⌃", Alt: "⌥", Shift: "⇧" };
  return chord
    .split("+")
    .map((p) => glyph[p] ?? p)
    .join("");
}

export interface BindingConflict {
  chord: string;
  actions: ShortcutAction[];
}

export type SetBindingResult = { ok: true } | { ok: false; reason: "invalid" } | { ok: false; reason: "conflict"; with: ShortcutAction };

export class KeybindingRegistry {
  private overrides: Partial<Record<ShortcutAction, string>> = {};

  constructor(private readonly storage: Storage | null = null) {
    this.load();
  }

  load(): void {
    this.overrides = {};
    let raw: unknown = null;
    try {
      const s = this.storage?.getItem(KEYBINDINGS_STORAGE_KEY);
      raw = s ? JSON.parse(s) : null;
    } catch {
      raw = null;
    }
    if (typeof raw !== "object" || raw === null) return;
    for (const action of SHORTCUT_ACTIONS) {
      const v = (raw as Record<string, unknown>)[action];
      const chord = typeof v === "string" ? normalizeChord(v) : null;
      if (chord && chord !== DEFAULT_BINDINGS[action]) this.overrides[action] = chord;
    }
    // A corrupted store must never leave two actions on one chord.
    for (const c of this.conflicts()) for (const a of c.actions) delete this.overrides[a];
  }

  private save(): void {
    try {
      this.storage?.setItem(KEYBINDINGS_STORAGE_KEY, JSON.stringify(this.overrides));
    } catch {
      // Unavailable storage: bindings still apply for this session.
    }
  }

  binding(action: ShortcutAction): string {
    const custom = this.overrides[action];
    if (custom) return custom;
    const fallback = DEFAULT_BINDINGS[action];
    // These defaults were introduced after users could already claim their chords.
    if (["addProject", "openSettings", "quit", "openFileMenu"].includes(action)
        && Object.values(this.overrides).includes(fallback)) return "";
    return fallback;
  }

  bindings(): Record<ShortcutAction, string> {
    const out = {} as Record<ShortcutAction, string>;
    for (const a of SHORTCUT_ACTIONS) out[a] = this.binding(a);
    return out;
  }

  isCustom(action: ShortcutAction): boolean {
    return action in this.overrides;
  }

  /** Action currently bound to `chord`, if any. */
  actionFor(chord: string, isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent)): ShortcutAction | null {
    return SHORTCUT_ACTIONS.find((a) => (a !== "openFileMenu" || !isMac) && this.binding(a) === chord) ?? null;
  }

  /** Rebinds `action`; refuses invalid chords and chords already owned by another action. */
  set(action: ShortcutAction, raw: string): SetBindingResult {
    const chord = normalizeChord(raw);
    if (!chord) return { ok: false, reason: "invalid" };
    const owner = this.actionFor(chord);
    if (owner && owner !== action) return { ok: false, reason: "conflict", with: owner };
    if (chord === DEFAULT_BINDINGS[action]) delete this.overrides[action];
    else this.overrides[action] = chord;
    this.save();
    return { ok: true };
  }

  reset(action?: ShortcutAction): void {
    if (action) delete this.overrides[action];
    else this.overrides = {};
    this.save();
  }

  conflicts(): BindingConflict[] {
    const byChord = new Map<string, ShortcutAction[]>();
    for (const a of SHORTCUT_ACTIONS) {
      const c = this.binding(a);
      if (!c) continue;
      byChord.set(c, [...(byChord.get(c) ?? []), a]);
    }
    return [...byChord.entries()].filter(([, as]) => as.length > 1).map(([chord, actions]) => ({ chord, actions }));
  }

  resolve(e: KeyLike, isMac: boolean): ShortcutAction | null {
    const chord = chordFromEvent(e, isMac);
    return chord ? this.actionFor(chord, isMac) : null;
  }

  label(action: ShortcutAction, isMac: boolean): string {
    return chordLabel(this.binding(action), isMac);
  }
}
