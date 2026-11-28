/**
 * UI/layout store for the locked 4-zone focus-first layout. Holds only
 * presentation state (never daemon truth) and persists the user's layout
 * preferences — including the right pane's Auto-open toggle.
 */
import type { ShortcutAction } from "../keybindings";
import type { RightTab } from "./reducer";

export type DockMode = "open" | "collapsed" | "maximized";

export const LAYOUT_STORAGE_KEY = "tamma.desktop.layout.v1";

/** Locked defaults (px) from DESKTOP-UI-UX-DESIGN §2. */
export const LOCKED_SIZES = { leftPx: 220, rightPx: 360, dockPx: 210, centerMinPx: 460 } as const;

interface Persisted {
  leftOpen: boolean;
  rightOpen: boolean;
  dockMode: DockMode;
  dockSplit: boolean;
  rightTab: RightTab;
  autoOpen: boolean;
  completedOpen: boolean;
}

const DEFAULTS: Persisted = {
  leftOpen: true,
  rightOpen: false,
  dockMode: "open",
  dockSplit: false,
  rightTab: "lawh",
  autoOpen: true,
  completedOpen: false,
};

const RIGHT_TABS: readonly RightTab[] = ["lawh", "browser", "simulator", "diff"];
const DOCK_MODES: readonly DockMode[] = ["open", "collapsed", "maximized"];

function sanitize(raw: unknown): Persisted {
  const out = { ...DEFAULTS };
  if (typeof raw !== "object" || raw === null) return out;
  const r = raw as Record<string, unknown>;
  for (const k of ["leftOpen", "rightOpen", "dockSplit", "autoOpen", "completedOpen"] as const) {
    if (typeof r[k] === "boolean") out[k] = r[k];
  }
  if (DOCK_MODES.includes(r["dockMode"] as DockMode)) out.dockMode = r["dockMode"] as DockMode;
  if (RIGHT_TABS.includes(r["rightTab"] as RightTab)) out.rightTab = r["rightTab"] as RightTab;
  return out;
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** Global views open in the center zone; the 4-zone shell stays intact. */
export type GlobalView = "orc" | "config" | "providers" | "tasks" | "inbox";
export const GLOBAL_VIEWS: readonly GlobalView[] = ["orc", "config", "providers", "tasks", "inbox"];

export const PREVIEW_STORAGE_KEY = "tamma.desktop.preview.v1";
export type DevicePreset = "desktop" | "tablet" | "phone";

export interface PendingRoute {
  prompt: string;
  source: string | null;
}

export class UiStore {
  leftOpen = $state(DEFAULTS.leftOpen);
  rightOpen = $state(DEFAULTS.rightOpen);
  dockMode = $state<DockMode>(DEFAULTS.dockMode);
  dockSplit = $state(DEFAULTS.dockSplit);
  rightTab = $state<RightTab>(DEFAULTS.rightTab);
  autoOpen = $state(DEFAULTS.autoOpen);
  completedOpen = $state(DEFAULTS.completedOpen);
  zen = $state(false);

  paletteOpen = $state(false);
  stopDaemonOpen = $state(false);
  view = $state<GlobalView>("orc");
  pendingNewWorkflow = $state<PendingRoute | null>(null);
  notice = $state<{ level: "info" | "error"; message: string } | null>(null);

  /** Selected sub-thread tabs (primary + 2-up split partner). */
  dockTab = $state<string | null>(null);
  dockSplitTab = $state<string | null>(null);

  /** Lawh decision to highlight in the Reading Room / right pane. */
  focusDecision = $state<string | null>(null);

  /** Orc stream row to scroll to (⌘K task jump); cleared once handled. */
  jumpTarget = $state<string | null>(null);

  /** Composer drafts per project; only cleared on a committed receipt. */
  drafts = $state<Record<string, string>>({});

  /** Unseen-attention markers for right-pane tabs suppressed by Auto-open off / Zen. */
  attentionBadges = $state<Record<RightTab, boolean>>({ lawh: false, browser: false, simulator: false, diff: false });

  // Effective visibility (Zen overrides without destroying the saved layout).
  showLeft = $derived(this.leftOpen && !this.zen);
  showRight = $derived(this.rightOpen && !this.zen);
  showDock = $derived(!this.zen && this.dockMode !== "collapsed");
  showDockStrip = $derived(!this.zen && this.dockMode === "collapsed");

  constructor(private readonly storage: Storage | null = safeStorage()) {
    this.load();
  }

  load(): void {
    let raw: unknown = null;
    try {
      const s = this.storage?.getItem(LAYOUT_STORAGE_KEY);
      raw = s ? JSON.parse(s) : null;
    } catch {
      raw = null;
    }
    const p = sanitize(raw);
    this.leftOpen = p.leftOpen;
    this.rightOpen = p.rightOpen;
    this.dockMode = p.dockMode;
    this.dockSplit = p.dockSplit;
    this.rightTab = p.rightTab;
    this.autoOpen = p.autoOpen;
    this.completedOpen = p.completedOpen;
  }

  save(): void {
    const p: Persisted = {
      leftOpen: this.leftOpen,
      rightOpen: this.rightOpen,
      dockMode: this.dockMode,
      dockSplit: this.dockSplit,
      rightTab: this.rightTab,
      autoOpen: this.autoOpen,
      completedOpen: this.completedOpen,
    };
    try {
      this.storage?.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(p));
    } catch {
      // Storage may be unavailable (private mode); layout still works in-memory.
    }
  }

  /** Any explicit pane toggle while in Zen leaves Zen with everything hidden. */
  private leaveZen(): void {
    if (!this.zen) return;
    this.zen = false;
    this.leftOpen = false;
    this.rightOpen = false;
    this.dockMode = "collapsed";
  }

  toggleLeft(): void {
    this.leaveZen();
    this.leftOpen = !this.leftOpen;
    this.save();
  }

  toggleRight(): void {
    this.leaveZen();
    this.rightOpen = !this.rightOpen;
    if (this.rightOpen) this.attentionBadges[this.rightTab] = false;
    this.save();
  }

  toggleDock(): void {
    this.leaveZen();
    this.dockMode = this.dockMode === "collapsed" ? "open" : "collapsed";
    this.save();
  }

  setDockMode(mode: DockMode): void {
    this.leaveZen();
    this.dockMode = mode;
    this.save();
  }

  toggleDockMaximize(): void {
    this.setDockMode(this.dockMode === "maximized" ? "open" : "maximized");
  }

  toggleDockSplit(): void {
    this.dockSplit = !this.dockSplit;
    this.save();
  }

  /** Zen Focus: hide left + right + bottom together; toggling again restores. */
  toggleZen(): void {
    this.zen = !this.zen;
  }

  setRightTab(tab: RightTab): void {
    this.rightTab = tab;
    this.attentionBadges[tab] = false;
    this.save();
  }

  openRight(tab: RightTab): void {
    this.leaveZen();
    this.rightOpen = true;
    this.setRightTab(tab);
  }

  /** Open a global view; selecting the active one again returns to orc. */
  openView(view: GlobalView): void {
    this.view = this.view === view && view !== "orc" ? "orc" : view;
  }

  closeView(): void {
    this.view = "orc";
  }

  setAutoOpen(on: boolean): void {
    this.autoOpen = on;
    this.save();
  }

  setCompletedOpen(open: boolean): void {
    this.completedOpen = open;
    this.save();
  }

  /**
   * orc published a Lawh decision / booted a preview or simulator. Auto-open
   * slides the pane in unless the user turned it off or is in Zen Focus, in
   * which case the tab is only badged.
   */
  attention(tab: RightTab): void {
    if (this.autoOpen && !this.zen) {
      this.rightOpen = true;
      this.setRightTab(tab);
    } else if (!(this.showRight && this.rightTab === tab)) {
      this.attentionBadges[tab] = true;
    }
  }

  dispatch(action: ShortcutAction): void {
    switch (action) {
      case "toggleLeft":
        return this.toggleLeft();
      case "toggleRight":
        return this.toggleRight();
      case "toggleDock":
        return this.toggleDock();
      case "toggleZen":
        return this.toggleZen();
      case "openPalette":
        this.paletteOpen = true;
        return;
      case "cycleRegion":
      case "cycleRegionBack":
        return cycleFocusRegion(action === "cycleRegionBack" ? -1 : 1);
    }
  }

  draftFor(projectId: string | null): string {
    return projectId ? (this.drafts[projectId] ?? "") : "";
  }

  setDraft(projectId: string, text: string): void {
    this.drafts[projectId] = text;
  }
}

/** F6 focus-region cycling across `[data-focus-region]` landmarks (§13). */
export function cycleFocusRegion(dir: 1 | -1, root: ParentNode = document): void {
  const regions = Array.from(root.querySelectorAll<HTMLElement>("[data-focus-region]"));
  if (regions.length === 0) return;
  const active = document.activeElement;
  const current = regions.findIndex((r) => active instanceof Node && r.contains(active));
  const next = regions[(current + dir + regions.length) % regions.length];
  next?.focus();
}

export const ui = new UiStore();
