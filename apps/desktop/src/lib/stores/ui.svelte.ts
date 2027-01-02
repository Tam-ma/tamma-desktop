/**
 * UI/layout store for the locked 4-zone focus-first layout. Holds only
 * presentation state (never daemon truth) and persists the user's layout
 * preferences — including the right pane's Auto-open toggle.
 */
import { openAddProject } from "../shell/new-project.svelte";
import { requestQuit } from "../shell/quit";
import { KeybindingRegistry, type SetBindingResult, type ShortcutAction } from "../keybindings";
import type { HandoffReceipt } from "../shell/handoff";
import type { PolicyChange } from "../ipc/types";
import type { ChatModelPick } from "../ipc/daemon-ops";
import type { DraftAttachment } from "../chat/pasted-attachments";
import { boundDraft, loadDrafts, saveDrafts, type StoredDraft } from "../chat/drafts";
import type { RightTab } from "./reducer";

import { resolveSettingsTarget, type LegacySettingsSection, type SettingsSectionId } from "../settings/pages";
import { i18n } from "../i18n/i18n.svelte";
import { DESIGN_BUDGET_SETTING } from "../lawh/escalation";
import { lawhAccess } from "../lawh/access.svelte";

export type DockMode = "open" | "collapsed" | "maximized";
export type DockPanel = "threads" | "terminal" | "tree";
export type ThemePref = "system" | "dark" | "light" | "high-contrast";
export type ResolvedTheme = "dark" | "light" | "high-contrast";
export type UsageTab = "usage" | "limits";
export type UsageRange = "24h" | "7d" | "30d" | "90d";
/** A Settings section: the two-level map's ids, plus the older ids that still resolve to a page. */
/** A short message in the corner, optionally with one action (e.g. "Open Roles"). */
export interface Notice {
  level: "info" | "error";
  message: string;
  action?: { label: string; run: () => void };
}

export type SettingsSection = SettingsSectionId | LegacySettingsSection;

export const LAYOUT_STORAGE_KEY = "tamma.desktop.layout.v1";

/** Locked defaults (px) from DESKTOP-UI-UX-DESIGN §2. */
export const LOCKED_SIZES = { leftPx: 220, rightPx: 360, dockPx: 210, centerMinPx: 460 } as const;

interface Persisted {
  leftOpen: boolean;
  rightOpen: boolean;
  dockMode: DockMode;
  dockSplit: boolean;
  rightTab: RightTab;
  showDiffPrTab: boolean;
  autoOpen: boolean;
  completedOpen: boolean;
  dockPanel: DockPanel;
  theme: ThemePref;
  usageRange: UsageRange;
}

const DEFAULTS: Persisted = {
  leftOpen: true,
  rightOpen: false,
  dockMode: "open",
  dockSplit: false,
  rightTab: "overview",
  showDiffPrTab: false,
  autoOpen: true,
  completedOpen: false,
  dockPanel: "threads",
  theme: "system",
  usageRange: "30d",
};

const DOCK_PANELS: readonly DockPanel[] = ["threads", "terminal", "tree"];
export const THEMES: readonly ThemePref[] = ["system", "dark", "light", "high-contrast"];
const USAGE_RANGES: readonly UsageRange[] = ["24h", "7d", "30d", "90d"];

const RIGHT_TABS: readonly RightTab[] = ["overview", "lawh", "browser", "simulator", "diff"];
const EXPERIMENTAL_RIGHT_TABS: Readonly<Partial<Record<RightTab, string>>> = {
  browser: "browser",
  simulator: "simulator",
};
const DOCK_MODES: readonly DockMode[] = ["open", "collapsed", "maximized"];

/** Returns true when `tab` is visible for the active host experimental flags and Settings toggles. */
export function isRightTabEnabled(
  tab: RightTab,
  experimental: readonly string[] = i18n.experimental,
  showDiffPrTab: boolean = ui.showDiffPrTab,
): boolean {
  if (tab === "overview") return true;
  // Lawh is only for signed-in people who turned it on: otherwise, no Decisions tab.
  if (tab === "lawh" && !lawhAccess.on) return false;
  // Diff / PR tab is hidden by default behind Settings -> Window -> "Show Diff / PR tab".
  if (tab === "diff") return showDiffPrTab;
  const flag = EXPERIMENTAL_RIGHT_TABS[tab];
  if (!flag) return true;
  return experimental.some((f) => f.trim().toLowerCase() === flag);
}

/** Resolve a requested or persisted right-pane tab to a visible tab. */
export function resolveRightTab(
  tab: RightTab,
  experimental: readonly string[] = i18n.experimental,
  showDiffPrTab: boolean = ui.showDiffPrTab,
): RightTab {
  if (isRightTabEnabled(tab, experimental, showDiffPrTab)) return tab;
  return RIGHT_TABS.find((t) => isRightTabEnabled(t, experimental, showDiffPrTab)) ?? "overview";
}

function sanitize(raw: unknown): Persisted {
  const out = { ...DEFAULTS };
  if (typeof raw !== "object" || raw === null) return out;
  const r = raw as Record<string, unknown>;
  for (const k of ["leftOpen", "rightOpen", "dockSplit", "showDiffPrTab", "autoOpen", "completedOpen"] as const) {
    if (typeof r[k] === "boolean") out[k] = r[k];
  }
  if (DOCK_MODES.includes(r["dockMode"] as DockMode)) out.dockMode = r["dockMode"] as DockMode;
  if (RIGHT_TABS.includes(r["rightTab"] as RightTab)) out.rightTab = r["rightTab"] as RightTab;
  if (DOCK_PANELS.includes(r["dockPanel"] as DockPanel)) out.dockPanel = r["dockPanel"] as DockPanel;
  if (THEMES.includes(r["theme"] as ThemePref)) out.theme = r["theme"] as ThemePref;
  if (USAGE_RANGES.includes(r["usageRange"] as UsageRange)) out.usageRange = r["usageRange"] as UsageRange;
  return out;
}

/** How long the person pauses before their drafts are stored. */
const DRAFT_PAUSE_MS = 500;

/**
 * A change being typed to a queued message: which one, its words before and the new ones, the
 * files it was sent with, and what there was to see when its box opened (the daemon's own
 * words for it; absent until the daemon has said).
 */
export interface QueueEdit {
  queueId: string;
  original: string;
  text: string;
  files: readonly string[];
  seen?: string;
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** Global views open in the center zone; the 4-zone shell stays intact. */
export type GlobalView = "orc" | "config" | "providers" | "tasks" | "inbox" | "keybindings" | "welcome" | "connectors" | "lineage" | "preferences" | "activity" | "tutorial";
export const GLOBAL_VIEWS: readonly GlobalView[] = ["orc", "config", "providers", "tasks", "inbox", "keybindings", "welcome", "connectors", "lineage", "preferences", "activity", "tutorial"];

/** `true` when the OS asks for reduced motion (animations are also disabled in CSS). */
export function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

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
  private selectedRightTab = $state<RightTab>(DEFAULTS.rightTab);
  showDiffPrTab = $state<boolean>(DEFAULTS.showDiffPrTab);
  rightTab = $derived<RightTab>(resolveRightTab(this.selectedRightTab, i18n.experimental, this.showDiffPrTab));
  autoOpen = $state(DEFAULTS.autoOpen);
  completedOpen = $state(DEFAULTS.completedOpen);
  dockPanel = $state<DockPanel>(DEFAULTS.dockPanel);
  theme = $state<ThemePref>(DEFAULTS.theme);
  zen = $state(false);

  /** Usage & Limits view state (range persists; tab/env are per session). */
  usageTab = $state<UsageTab>("usage");
  usageRange = $state<UsageRange>(DEFAULTS.usageRange);
  usageEnv = $state<string>("all");
  /** Inline `/usage-limits` snapshot card above the composer. */
  usageCard = $state(false);
  /** Thread tree inspector selection (dock "Tree" panel). */
  treeSelection = $state<string | null>(null);

  paletteOpen = $state(false);
  /** Mid-run `POLICY.CHANGED` toast (D6-2 AC8): what changed and which workflows re-read it. */
  policyToast = $state<{ change: PolicyChange; workflows: string[] } | null>(null);
  /** Status-bar Autonomy Dial popover (⌘L). */
  dialOpen = $state(false);
  /** Document selected in the Lineage inspector (D6-3). */
  lineageDocument = $state<string | null>(null);
  quitCount = $state<number | null>(null);
  view = $state<GlobalView>("orc");
  /** The open Settings section and page (docs/design/DESKTOP-VISUAL-SYSTEM.md §5.5). */
  settingsSection = $state<SettingsSectionId>("ai-accounts");
  settingsPage = $state<string>("accounts");
  /** A provider whose add-account dialog Settings opens next (`addProviderAccount`), then clears. */
  pendingProviderAdd = $state<string | null>(null);
  /** The project whose Juice budget Settings shows next (`openDesignBudget`), then clears. */
  pendingBudgetProject = $state<string | null>(null);
  /** Non-null when a `tamma://pair` deep link (or explicit action) asked to start/focus phone pairing. */
  pairingLaunch = $state<{ sessionId: string | null; nonce: number } | null>(null);
  private pairingNonce = 0;
  pendingNewWorkflow = $state<PendingRoute | null>(null);
  notice = $state<Notice | null>(null);
  /** Bumped when saved role rankings changed outside the Roles page (it reloads). */
  rolesRevision = $state(0);

  /** Selected sub-thread tabs (primary + 2-up split partner). */
  dockTab = $state<string | null>(null);
  dockSplitTab = $state<string | null>(null);

  /** Checkpoint requested by the project's Activity view. */
  focusCheckpoint = $state<string | null>(null);
  focusCheckpointRequest = $state(0);
  /** Lawh decision to highlight in the Reading Room / right pane. */
  focusDecision = $state<string | null>(null);
  /** Bumped on every request to show `focusDecision`, so asking for the same card again scrolls to it again. */
  focusDecisionRequest = $state(0);

  /** Orc stream row to scroll to (⌘K task jump); cleared once handled. */
  jumpTarget = $state<string | null>(null);

  /** Last inbound live handoff (D1-5): which workflow / cursor / mode it focused. */
  handoff = $state<HandoffReceipt | null>(null);

  /** Rebindable shortcuts (D5-6); `keysVersion` makes label reads reactive. */
  readonly keys: KeybindingRegistry;
  keysVersion = $state(0);
  fileMenuOpen = $state(false);

  /** Element focused before a modal surface opened (restored on Escape / close). */
  private lastFocus: HTMLElement | null = null;

  /** Composer drafts per project; cleared once the message is in the queue. Kept across a restart. */
  drafts = $state<Record<string, string>>({});

  /** Projects whose stored draft did not fit the message floors and was cut (see `chat/drafts`). */
  draftCut = $state<Record<string, boolean>>({});
  /** Projects whose draft storage had no room for, in full, when it was last written. */
  private draftsUnkept = $state<string[]>([]);
  /** Per project: the change the person is typing to a message in the queue. */
  queueEdits = $state<Record<string, QueueEdit>>({});

  /** Pasted text file attachments staged in the composer, per project. */
  draftAttachments = $state<Record<string, DraftAttachment[]>>({});

  /** The account, model and options chosen in the message box, per conversation. */
  chatPicks = $state<Record<string, ChatModelPick | null>>({});

  /** Unseen-attention markers for right-pane tabs suppressed by Auto-open off / Zen. */
  attentionBadges = $state<Record<RightTab, boolean>>({ overview: false, lawh: false, browser: false, simulator: false, diff: false });

  /** Standalone thread blocked-install notices dismissed with "Not now" for this app session. */
  dismissedBlockedInstallKeys = $state<Record<string, boolean>>({});

  // Effective visibility (Zen overrides without destroying the saved layout).
  showLeft = $derived(this.leftOpen && !this.zen);
  showRight = $derived(this.rightOpen && !this.zen);
  showDock = $derived(!this.zen && this.dockMode !== "collapsed");
  showDockStrip = $derived(!this.zen && this.dockMode === "collapsed");
  /** Settings is a full page: the sub-agent panel steps aside while it is open. */
  settingsOpen = $derived(this.view === "config" || this.view === "preferences");

  constructor(private readonly storage: Storage | null = safeStorage()) {
    this.keys = new KeybindingRegistry(storage);
    this.load();
    for (const [project, draft] of Object.entries(loadDrafts(storage))) {
      this.drafts[project] = draft.text;
      if (draft.attachments.length) this.draftAttachments[project] = draft.attachments;
      if (draft.cut) this.draftCut[project] = true;
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", () => this.flushDrafts());
      document.addEventListener("visibilitychange", () => {
        if (document.visibilityState === "hidden") this.flushDrafts();
      });
    }
  }

  /** Drafts not stored yet, whether a pasted file is among what changed, and the pause timer. */
  private draftsChanged = false;
  private draftFilesChanged = false;
  private draftTimer: ReturnType<typeof setTimeout> | null = null;

  /** Stores the drafts once the person pauses. */
  private saveDrafts(files = false): void {
    this.draftsChanged = true;
    this.draftFilesChanged ||= files;
    if (this.draftTimer !== null) clearTimeout(this.draftTimer);
    this.draftTimer = setTimeout(() => this.flushDrafts(), DRAFT_PAUSE_MS);
  }

  /**
   * Writes every project's draft now, bounded, so it survives the app closing: after a pause,
   * when the message box loses focus, and when the window closes or the app quits.
   */
  flushDrafts(): void {
    if (this.draftTimer !== null) clearTimeout(this.draftTimer);
    this.draftTimer = null;
    if (!this.draftsChanged) return;
    const all: Record<string, StoredDraft> = {};
    for (const project of new Set([...Object.keys(this.drafts), ...Object.keys(this.draftAttachments), ...Object.keys(this.draftCut)])) {
      const bounded = boundDraft(this.drafts[project] ?? "", this.draftAttachments[project] ?? []);
      all[project] = { ...bounded, cut: bounded.cut || this.draftCut[project] === true };
    }
    this.draftsUnkept = saveDrafts(this.storage, all, this.draftFilesChanged);
    this.draftsChanged = false;
    // Files there was no room for are tried again with the next change.
    this.draftFilesChanged = this.draftsUnkept.length > 0;
  }

  /** Whether part of this project's draft will not be kept if the app closes, or was not. */
  draftCutFor(projectId: string | null): boolean {
    if (!projectId) return false;
    if (this.draftCut[projectId] || this.draftsUnkept.includes(projectId)) return true;
    return boundDraft(this.drafts[projectId] ?? "", this.draftAttachments[projectId] ?? []).cut;
  }

  /** Current label for a shortcut on this platform (reactive). */
  shortcutLabel(action: ShortcutAction, isMac: boolean): string {
    void this.keysVersion;
    return this.keys.label(action, isMac);
  }

  setBinding(action: ShortcutAction, chord: string): SetBindingResult {
    const r = this.keys.set(action, chord);
    if (r.ok) this.keysVersion += 1;
    return r;
  }

  resetBindings(action?: ShortcutAction): void {
    this.keys.reset(action);
    this.keysVersion += 1;
  }

  /** Remember what had focus before opening a modal surface. */
  rememberFocus(): void {
    if (typeof document === "undefined") return;
    const a = document.activeElement;
    this.lastFocus = a instanceof HTMLElement && a !== document.body ? a : null;
  }

  /** Return focus to where it was (Escape / close); `false` when nothing was remembered. */
  restoreFocus(): boolean {
    const el = this.lastFocus;
    this.lastFocus = null;
    if (!el || !el.isConnected) return false;
    el.focus();
    return true;
  }

  openPalette(): void {
    if (!this.paletteOpen) this.rememberFocus();
    this.paletteOpen = true;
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
    this.selectedRightTab = p.rightTab;
    this.showDiffPrTab = p.showDiffPrTab;
    this.autoOpen = p.autoOpen;
    this.completedOpen = p.completedOpen;
    this.dockPanel = p.dockPanel;
    this.theme = p.theme;
    this.usageRange = p.usageRange;
    this.applyTheme();
  }

  save(): void {
    const p: Persisted = {
      leftOpen: this.leftOpen,
      rightOpen: this.rightOpen,
      dockMode: this.dockMode,
      dockSplit: this.dockSplit,
      rightTab: this.selectedRightTab,
      showDiffPrTab: this.showDiffPrTab,
      autoOpen: this.autoOpen,
      completedOpen: this.completedOpen,
      dockPanel: this.dockPanel,
      theme: this.theme,
      usageRange: this.usageRange,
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
    // Settings is a full page with no sub-agent panel; the shortcut waits until you are back.
    if (this.settingsOpen) return;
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

  setShowDiffPrTab(enabled: boolean): void {
    this.showDiffPrTab = enabled;
    this.save();
  }

  setRightTab(tab: RightTab): void {
    if (!isRightTabEnabled(tab, i18n.experimental, this.showDiffPrTab)) return;
    this.selectedRightTab = tab;
    this.attentionBadges[tab] = false;
    this.save();
  }

  openRight(tab: RightTab): void {
    if (!isRightTabEnabled(tab, i18n.experimental, this.showDiffPrTab)) return;
    this.leaveZen();
    this.rightOpen = true;
    this.setRightTab(tab);
  }

  /** Open the Decisions pane on this decision's card. */
  openDecision(decisionId: string): void {
    // Signed out (or turned off) the decision is answered inline in the chat; no pane to open.
    if (!lawhAccess.on) return;
    this.focusDecision = decisionId;
    this.focusDecisionRequest += 1;
    this.openRight("lawh");
  }

  openCheckpoint(checkpointId: string): void {
    if (!this.showDiffPrTab) {
      // Nothing is remembered: turning the tab on later must not jump to this checkpoint.
      this.notice = {
        level: "info",
        message: i18n.t("overview.diffHiddenNotice"),
        action: {
          label: i18n.t("overview.diffHiddenAction"),
          run: () => this.showSettings("appearance", "window"),
        },
      };
      return;
    }
    this.focusCheckpoint = checkpointId;
    this.focusCheckpointRequest += 1;
    this.openRight("diff");
  }

  /** Open a global view; selecting the active one again returns to orc. */
  openView(view: GlobalView): void {
    // Configuration lives in Settings only: the old standalone views are pages there now.
    if (view === "config") return this.openSettings("advanced");
    if (view === "preferences") return this.openSettings("appearance");
    if (view === "keybindings") return this.openSettings("keybindings");
    if (view === "connectors") return this.openSettings("connectors");
    if (this.view === view && view !== "orc") {
      this.view = "orc";
      return;
    }
    this.view = view;
  }

  /**
   * Open Settings at a section (and optionally one of its pages). Asking for the
   * page that is already showing closes Settings, so launchers work as toggles.
   */
  openSettings(section: SettingsSection = "ai-accounts", page?: string): void {
    const target = resolveSettingsTarget(section, page, i18n.experimental);
    if (this.settingsOpen && this.settingsSection === target.section && (page === undefined || this.settingsPage === target.page)) {
      this.view = "orc";
      return;
    }
    this.showSettings(section, page);
  }

  /**
   * Settings → AI accounts with the add-account dialog open for `driver`: where a tool Tamma
   * didn't find is chosen by its file (Welcome's "Choose the file…").
   */
  addProviderAccount(driver: string): void {
    this.pendingProviderAdd = driver;
    this.showSettings("ai-accounts", "accounts");
  }

  /**
   * Settings → Automation → Juice budget for `projectId`: where a card that asked before a design
   * links, so the budget shown is the card's project's, whichever project is active.
   */
  openDesignBudget(projectId: string): void {
    this.pendingBudgetProject = projectId;
    this.showSettings(DESIGN_BUDGET_SETTING.section, DESIGN_BUDGET_SETTING.page);
  }

  /** Go to a Settings page without the toggle behaviour (navigation inside Settings, deep links). */
  showSettings(section: SettingsSection, page?: string): void {
    const target = resolveSettingsTarget(section, page, i18n.experimental);
    this.settingsSection = target.section;
    this.settingsPage = target.page;
    this.view = "preferences";
  }

  setSettingsSection(section: SettingsSection, page?: string): void {
    const target = resolveSettingsTarget(section, page, i18n.experimental);
    this.settingsSection = target.section;
    this.settingsPage = target.page;
  }

  /** Navigate directly to Settings → Devices and trigger the phone-pairing flow (never toggles closed). */
  openPairing(sessionId?: string | null): void {
    this.showSettings("devices", "devices");
    this.pairingNonce += 1;
    this.pairingLaunch = { sessionId: sessionId ?? null, nonce: this.pairingNonce };
  }

  clearPairingLaunch(): void {
    this.pairingLaunch = null;
  }

  closeView(): void {
    this.view = "orc";
  }

  setAutoOpen(on: boolean): void {
    this.autoOpen = on;
    this.save();
  }

  /** Effective theme for the current system preference. */
  get resolvedTheme(): ResolvedTheme {
    if (this.theme !== "system") return this.theme;
    const light = typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-color-scheme: light)").matches;
    return light ? "light" : "dark";
  }

  setTheme(theme: ThemePref): void {
    this.theme = theme;
    this.applyTheme();
    this.save();
  }

  /** Sun/moon toggle: flip the effective theme and pin it (high contrast → light). */
  toggleTheme(): void {
    this.setTheme(this.resolvedTheme === "light" ? "dark" : "light");
  }

  applyTheme(): void {
    if (typeof document === "undefined") return;
    const root = document.documentElement;
    if (this.theme === "system") delete root.dataset["theme"];
    else root.dataset["theme"] = this.theme;
  }

  setDockPanel(panel: DockPanel): void {
    this.dockPanel = panel;
    if (this.dockMode === "collapsed") this.dockMode = "open";
    this.save();
  }

  /** Open Usage & Limits (⌘U, top-bar chip popover, `/usage-limits` card link). */
  openUsage(tab: UsageTab = this.usageTab): void {
    this.usageTab = tab;
    this.view = "providers";
  }

  setUsageRange(range: UsageRange): void {
    this.usageRange = range;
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
    if (!isRightTabEnabled(tab, i18n.experimental, this.showDiffPrTab)) {
      // Without Lawh the Decisions tab is off, but a pending decision still shows (and opens) in Overview.
      if (tab !== "lawh") return;
      tab = "overview";
    }
    if (this.autoOpen && !this.zen) {
      this.rightOpen = true;
      this.setRightTab(tab);
    } else if (!(this.showRight && this.rightTab === tab)) {
      this.attentionBadges[tab] = true;
    }
  }

  dispatch(action: ShortcutAction): void {
    switch (action) {
      case "addProject":
        openAddProject("folder");
        return;
      case "quit":
        void requestQuit();
        return;
      case "openSettings":
        return this.showSettings(this.settingsSection, this.settingsPage);
      case "openFileMenu":
        this.fileMenuOpen = true;
        return;
      case "toggleLeft":
        return this.toggleLeft();
      case "toggleRight":
        return this.toggleRight();
      case "toggleDock":
        return this.toggleDock();
      case "toggleZen":
        return this.toggleZen();
      case "openPalette":
        this.openPalette();
        return;
      case "openUsage":
        if (this.view === "providers") this.closeView();
        else this.openUsage();
        return;
      case "openDial":
        if (!this.dialOpen) this.rememberFocus();
        this.dialOpen = !this.dialOpen;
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
    delete this.draftCut[projectId];
    this.saveDrafts();
  }

  attachmentsFor(projectId: string | null): DraftAttachment[] {
    return projectId ? (this.draftAttachments[projectId] ?? []) : [];
  }

  setAttachments(projectId: string, attachments: DraftAttachment[]): void {
    if (attachments.length) this.draftAttachments[projectId] = attachments;
    else delete this.draftAttachments[projectId];
    this.saveDrafts(true);
  }

  addAttachment(projectId: string, attachment: DraftAttachment): void {
    this.draftAttachments[projectId] = [...(this.draftAttachments[projectId] ?? []), attachment];
    this.saveDrafts(true);
  }

  removeAttachment(projectId: string, id: string): void {
    const next = (this.draftAttachments[projectId] ?? []).filter((a) => a.id !== id);
    this.setAttachments(projectId, next);
  }

  /** The model this conversation sends with; null follows the project's own default. */
  chatPickFor(projectId: string | null): ChatModelPick | null {
    return projectId ? (this.chatPicks[projectId] ?? null) : null;
  }

  setChatPick(projectId: string, pick: ChatModelPick | null): void {
    if (pick) this.chatPicks[projectId] = pick;
    else delete this.chatPicks[projectId];
  }
}

/** Landmark order for F6 cycling: LeftNav → MainCanvas → BottomDock → RightInspector. */
export const FOCUS_REGION_ORDER = ["left", "main", "dock", "right"] as const;

/** Visible landmarks in canonical F6 order (unnamed regions follow, in DOM order). */
export function focusRegions(root: ParentNode = document): HTMLElement[] {
  const regions = Array.from(root.querySelectorAll<HTMLElement>("[data-focus-region]"));
  const rank = (el: HTMLElement): number => {
    const i = (FOCUS_REGION_ORDER as readonly string[]).indexOf(el.dataset["focusRegion"] ?? "");
    return i < 0 ? FOCUS_REGION_ORDER.length : i;
  };
  return regions.map((el, i) => ({ el, i })).sort((a, b) => rank(a.el) - rank(b.el) || a.i - b.i).map((x) => x.el);
}

/** F6 focus-region cycling across `[data-focus-region]` landmarks (§13). */
export function cycleFocusRegion(dir: 1 | -1, root: ParentNode = document): void {
  const regions = focusRegions(root);
  if (regions.length === 0) return;
  const active = document.activeElement;
  // Regions nest (the dock lives inside the main canvas): the innermost one owns focus.
  const owners = regions.filter((r) => active instanceof Node && r.contains(active));
  const owner = owners.find((r) => !owners.some((o) => o !== r && r.contains(o)));
  const current = owner ? regions.indexOf(owner) : -1;
  const next = current < 0 && dir < 0 ? regions[regions.length - 1] : regions[(current + dir + regions.length) % regions.length];
  next?.focus();
}

export const ui = new UiStore();
