/**
 * The Settings map (docs/design/DESKTOP-VISUAL-SYSTEM.md §5.5): every
 * configuration surface in the app, as section → page. Settings is the single
 * home for configuration; quick controls elsewhere (status bar, title bar,
 * welcome) read and write the same values and link back here.
 *
 * Each page is sized to fit one window without a long scroll, so big panels
 * are split across pages instead of stacked.
 */
import { en } from "../i18n/catalog.en";
import type { IconName } from "../components/primitives/Icon.svelte";
import { roleNameKey, WORK_ROLE_IDS } from "./roles";

export type SettingsSectionId =
  | "providers"
  | "git"
  | "connectors"
  | "agents"
  | "devices"
  | "notifications"
  | "updates"
  | "appearance"
  | "keybindings"
  | "advanced"
  | "tamma-ai"
  | "about";

export interface SettingsPageDef {
  id: string;
  label: string;
  /** One sentence under the page title. */
  summary: string;
  /** Extra words the settings search matches (lower case). */
  keywords: string;
  /** Optional small pill label shown next to the page name (e.g. "Experimental"). */
  badge?: string;
  /** Optional experimental launch flag required before this page is visible or reachable. */
  experimentalFlag?: string;
}

export interface SettingsSectionDef {
  id: SettingsSectionId;
  label: string;
  icon: IconName;
  group: "Work" | "App" | "Advanced";
  pages: readonly SettingsPageDef[];
}

/** The names of the kinds of work on the Roles page (display labels), so search finds a role card by its name. */
const ROLE_NAMES = WORK_ROLE_IDS.map((id) => en[roleNameKey(id)])
  .join(" ")
  .toLowerCase();

export const SETTINGS_SECTIONS: readonly SettingsSectionDef[] = [
  {
    id: "providers",
    label: "Providers",
    icon: "cpu",
    group: "Work",
    pages: [
      { id: "accounts", label: "Accounts", summary: "The AI accounts Tamma works through, their sign-in and their models.", keywords: "subscriptions claude code codex gemini cursor opencode cli sign in login models account provider" },
      { id: "fallback", label: "When one runs out", summary: "What Tamma switches to when an account hits its limit, and when it switches back.", keywords: "fallback failover routing switch order next limit quota exhausted recovery threshold simulate" },
    ],
  },
  {
    id: "git",
    label: en["project.projects"],
    icon: "branch",
    group: "Work",
    pages: [
      { id: "projects", label: en["project.yours"], summary: "The repositories Tamma knows about.", keywords: "repositories repos git projects workspace" },
      { id: "worktrees", label: en["project.worktrees"], summary: "The working copies Tamma has created, with their branches.", keywords: "worktrees working copies branches checkout" },
    ],
  },
  {
    id: "connectors",
    label: "Connectors",
    icon: "route",
    group: "Work",
    pages: [{ id: "main", label: "Connectors", summary: "GitHub, Linear and Jira accounts, branch stacks and publishing.", keywords: "github gitlab gitea linear jira sync stacks publish issues accounts connectors" }],
  },
  {
    id: "agents",
    label: "Agents",
    icon: "threads",
    group: "Work",
    pages: [
      { id: "autonomy", label: "Autonomy", summary: "How much Tamma does without asking you first.", keywords: "autonomy dial trust ask approve level policy" },
      { id: "approvals", label: "Approvals", summary: "Which changes always need a person, and how many reviews are required.", keywords: "review approvals breaking changes gates humans autonomy" },
      {
        id: "fast-decisions",
        label: en["fastDecisions.title"],
        summary: en["fastDecisions.summary"],
        keywords: "fast decisions typesafe jev consent key api model size clarity intent triage notifications",
        badge: en["fastDecisions.badge"],
      },
      {
        id: "roles",
        label: en["roles.page.label"],
        summary: en["roles.page.summary"],
        keywords:
          `roles routing ranking order rank orch orchestrator chat qa accounts models model picker default providers fallback first next drag rules allow deny policy task ${ROLE_NAMES}`,
      },
      { id: "messaging", label: "Messaging", summary: "Whether agents may message other threads.", keywords: "agents messaging threads cross project send wait" },
      {
        id: "environments",
        label: en["environments.page.label"],
        summary: en["environments.page.summary"],
        keywords: "environments production prod staging qa dev local ssh hosts kubernetes kubectl context database db server label read-only redacted access",
      },
      {
        id: "net-hosts",
        label: en["netHosts.page.label"],
        summary: en["netHosts.page.summary"],
        keywords: "sites secrets hosts curl wget token api key approved allow remember revoke cookie redirect sign in warn block list caller network",
      },
      {
        id: "prompts",
        label: en["prompts.page.label"],
        summary: en["prompts.page.summary"],
        keywords: "prompts prompt templates system instructions role action plan implement fix test review docs triage acceptance developer tester architect senior writer edit reset override project built-in",
      },
    ],
  },
  {
    id: "devices",
    label: "Mobile devices",
    icon: "smartphone",
    group: "Work",
    pages: [
      { id: "devices", label: "Paired devices", summary: "Pair a phone, approve pairing requests and remove devices.", keywords: "mobile phone companion qr pair approve revoke devices" },
      { id: "connection", label: "Connection", summary: "How phones reach this computer.", keywords: "mobile lan relay remote network transport connection" },
    ],
  },
  {
    id: "notifications",
    label: "Notifications",
    icon: "message",
    group: "App",
    pages: [{ id: "main", label: "Notifications", summary: "How much is announced, and a preview of each level.", keywords: "announcements screen reader verbosity accessibility quiet verbose" }],
  },
  {
    id: "updates",
    label: "Updates",
    icon: "refresh",
    group: "App",
    pages: [{ id: "main", label: "Updates", summary: "The installed version and new releases.", keywords: "update version release download restart check" }],
  },
  {
    id: "appearance",
    label: "Appearance",
    icon: "sun",
    group: "App",
    pages: [
      { id: "theme", label: "Theme & language", summary: "Light, dark or high contrast, and the interface language.", keywords: "theme dark light high contrast system language locale arabic english rtl" },
      { id: "window", label: "Window & panels", summary: "What happens when the window closes and when panels open by themselves.", keywords: "close background quit keep running side panel auto open welcome" },
    ],
  },
  {
    id: "keybindings",
    label: "Keyboard shortcuts",
    icon: "command",
    group: "App",
    pages: [{ id: "main", label: "Keyboard shortcuts", summary: "Change any shortcut. Conflicts are refused and every change can be reset.", keywords: "keybindings shortcuts hotkeys keyboard rebind" }],
  },
  {
    id: "advanced",
    label: "Advanced",
    icon: "sliders",
    group: "Advanced",
    pages: [
      { id: "presets", label: "Presets", summary: "Start from a ready-made configuration and see what is waiting to be applied.", keywords: "presets configuration config studio defaults pending changes apply undo" },
      { id: "file", label: "Configuration file", summary: "Edit the same configuration as text.", keywords: "toml power config file text editor" },
      { id: "layers", label: "Layers", summary: "Where each value comes from, and importing an older setup.", keywords: "layers provenance resolved built-in project desktop import legacy validate" },
      { id: "assistant", label: "Ask Tamma", summary: "Describe a change in words and review what Tamma proposes.", keywords: "ask tamma configure proposal natural language" },
      { id: "cli", label: "Command-line tool", summary: "Install the tamma command on your PATH to use it from any terminal.", keywords: "cli command line tool tools terminal path install tamma symlink git node npm gh" },
    ],
  },
  {
    id: "tamma-ai",
    label: "Tamma AI account",
    icon: "sparkles",
    group: "Advanced",
    pages: [{ id: "main", label: "Tamma AI account", summary: "The optional online planning service and your sign-in to it.", keywords: "account sign in cloud tamma ai optional github app updates webhooks events issues installation repositories privacy download data delete account" }],
  },
  {
    id: "about",
    label: "About",
    icon: "info",
    group: "Advanced",
    pages: [{ id: "main", label: "About", summary: "Which version of Tamma you are running.", keywords: "about version build support privacy policy terms legal" }],
  },
];

/** Experimental pages appended only when the host enabled their launch flag. */
const EXPERIMENTAL_SECTION_PAGES: Readonly<Partial<Record<SettingsSectionId, readonly SettingsPageDef[]>>> = {};

/** Section ids used before the two-level map; still accepted everywhere. */
const LEGACY_TARGETS: Readonly<Record<string, { section: SettingsSectionId; page: string }>> = {
  general: { section: "appearance", page: "theme" },
  projects: { section: "git", page: "projects" },
  routing: { section: "advanced", page: "presets" },
};

export type LegacySettingsSection = "general" | "projects" | "routing";

/** Pages that moved to another section; their old `section/page` deep links still land on the new place. */
const MOVED_PAGES: Readonly<Record<string, SettingsTarget>> = {
  "providers/work-roles": { section: "agents", page: "roles" },
};

export interface SettingsTarget {
  section: SettingsSectionId;
  page: string;
}

function hasFlag(experimental: readonly string[], flag: string): boolean {
  const wanted = flag.trim().toLowerCase();
  return experimental.some((f) => f.trim().toLowerCase() === wanted);
}

/** Visible settings catalog for the active host experimental flags. */
export function settingsSections(experimental: readonly string[] = []): readonly SettingsSectionDef[] {
  if (experimental.length === 0) return SETTINGS_SECTIONS;
  return SETTINGS_SECTIONS.map((section) => {
    const extras = (EXPERIMENTAL_SECTION_PAGES[section.id] ?? []).filter(
      (p) => !p.experimentalFlag || hasFlag(experimental, p.experimentalFlag),
    );
    return extras.length > 0 ? { ...section, pages: [...section.pages, ...extras] } : section;
  });
}

export function settingsSection(id: SettingsSectionId, experimental: readonly string[] = []): SettingsSectionDef {
  const found = settingsSections(experimental).find((s) => s.id === id);
  if (!found) throw new Error(`unknown settings section: ${id}`);
  return found;
}

/** Resolve a section (new or legacy id) and optional page to a real visible page. Unknown or gated values fall back to the first visible page. */
export function resolveSettingsTarget(
  section: string | undefined,
  page?: string | null,
  experimental: readonly string[] = [],
): SettingsTarget {
  const sections = settingsSections(experimental);
  const moved = MOVED_PAGES[`${section}/${page}`];
  if (moved) return moved;
  const legacy = section ? LEGACY_TARGETS[section] : undefined;
  const def = sections.find((s) => s.id === (legacy?.section ?? section)) ?? sections[0]!;
  const wanted = page ?? legacy?.page;
  const pageDef = def.pages.find((p) => p.id === wanted) ?? def.pages[0]!;
  return { section: def.id, page: pageDef.id };
}

export interface SettingsSearchHit extends SettingsTarget {
  sectionLabel: string;
  pageLabel: string;
}

/** Every visible page whose section, label, summary or keywords contain all the words typed. */
export function searchSettings(query: string, experimental: readonly string[] = []): SettingsSearchHit[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const hits: SettingsSearchHit[] = [];
  for (const s of settingsSections(experimental)) {
    for (const p of s.pages) {
      const hay = `${s.label} ${p.label} ${p.summary} ${p.keywords}`.toLowerCase();
      if (words.every((w) => hay.includes(w))) hits.push({ section: s.id, page: p.id, sectionLabel: s.label, pageLabel: p.label });
    }
  }
  return hits;
}
