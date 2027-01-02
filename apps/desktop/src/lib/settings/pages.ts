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
import { roleNameKey, ROLE_IDS } from "./roles";

export type SettingsSectionId =
  | "ai-accounts"
  | "automation"
  | "projects"
  | "connectors"
  | "devices"
  | "notifications"
  | "updates"
  | "appearance"
  | "keybindings"
  | "storage"
  | "tamma-ai"
  | "advanced"
  | "about";

/**
 * One setting a person can change (or look up) on a page. Every setting lives on exactly
 * one page; search finds it by its label and keywords. Modelled on T3 Code's
 * `SETTINGS_SEARCH_ITEMS` (apps/web/src/components/settings/settingsSearch.ts).
 */
export interface SettingDef {
  /** Stable key, unique across all of Settings. */
  key: string;
  label: string;
  /** Extra words the settings search matches (lower case). */
  keywords?: string;
}

export interface SettingsPageDef {
  id: string;
  label: string;
  /** One sentence under the page title. */
  summary: string;
  /** Extra words the settings search matches (lower case). */
  keywords: string;
  /** The settings this page owns. */
  settings: readonly SettingDef[];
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
const ROLE_NAMES = ROLE_IDS.map((id) => en[roleNameKey(id)])
  .join(" ")
  .toLowerCase();

export const SETTINGS_SECTIONS: readonly SettingsSectionDef[] = [
  {
    id: "ai-accounts",
    label: "AI accounts",
    icon: "cpu",
    group: "Work",
    pages: [
      {
        id: "accounts",
        label: "Accounts",
        summary: "The AI accounts Tamma works through, their sign-in, keys and models.",
        keywords: "subscriptions claude code codex gemini cursor opencode cli sign in login models account provider",
        settings: [
          { key: "account.add", label: "Add an account", keywords: "new provider subscription" },
          { key: "account.sign-in", label: "Sign in to an account", keywords: "login authenticate" },
          { key: "account.models", label: "Models each account offers", keywords: "model list default" },
          { key: "account.keys", label: "Keys", keywords: "api key secret environment variable keychain 1password reference" },
          { key: "account.folder", label: "Account folder", keywords: "home directory path config" },
          { key: "account.color", label: "Account colour", keywords: "accent color" },
        ],
      },
      {
        id: "fallback",
        label: "When one runs out",
        summary: "What Tamma switches to when an account hits its limit, and when it switches back.",
        keywords: "fallback failover routing switch order next limit quota exhausted recovery threshold simulate",
        settings: [
          { key: "switching.compatible", label: "Switch only between compatible models", keywords: "tier group" },
          { key: "switching.return", label: "Switch back when the preferred account recovers", keywords: "return recovery" },
          { key: "switching.threshold", label: "Switch to another account at", keywords: "percent usage limit threshold" },
          { key: "switching.preview", label: "Which account runs next", keywords: "simulate dry run preview order" },
        ],
      },
      {
        // Roles is the only place that ranks accounts and models; nothing else in Settings
        // edits rankings or role rules.
        id: "roles",
        label: en["roles.page.label"],
        summary: en["roles.page.summary"],
        keywords: `roles routing ranking order rank priority orch orchestrator chat qa accounts models model picker default fallback first next drag rules allow deny policy task ${ROLE_NAMES}`,
        settings: [
          { key: "roles.rankings", label: "Which accounts and models do each kind of work", keywords: "ranking order priority" },
          { key: "roles.rules", label: "Accounts and models a kind of work may not use", keywords: "rules allow deny policy" },
        ],
      },
    ],
  },
  {
    id: "automation",
    label: "Automation",
    icon: "threads",
    group: "Work",
    pages: [
      {
        id: "autonomy",
        label: "Autonomy",
        summary: "How much Tamma does without asking you first.",
        keywords: "autonomy dial trust ask approve level policy",
        settings: [
          { key: "autonomy.level", label: "Autonomy level", keywords: "dial slider" },
          { key: "autonomy.preset", label: "Start from a preset", keywords: "presets defaults configuration ready-made" },
          { key: "autonomy.built-in", label: "What runs at your automation level", keywords: "built-in levels actions thresholds always ask" },
          { key: "autonomy.tutorial", label: en["tutorial.settings.title"], keywords: "tutorial learn paused start review" },
        ],
      },
      {
        id: "approvals",
        label: "Approvals",
        summary: "Which changes always need a person, and how many reviews are required.",
        keywords: "review approvals breaking changes gates humans",
        settings: [
          { key: "review.human-on-breaking", label: "Humans approve breaking changes", keywords: "breaking person" },
          { key: "review.min-approvals", label: "Required review approvals", keywords: "reviews count" },
        ],
      },
      {
        id: "messaging",
        label: "Messaging",
        summary: "Whether agents may message other threads.",
        keywords: "agents messaging threads cross project send wait",
        settings: [
          { key: "messaging.enabled", label: "Let agents message other threads" },
          { key: "messaging.cross-project", label: "Allow cross-project messages", keywords: "other projects" },
        ],
      },
      {
        id: "fast-decisions",
        label: en["fastDecisions.title"],
        summary: en["fastDecisions.summary"],
        keywords: "fast decisions typesafe jev model size clarity intent triage",
        badge: en["fastDecisions.badge"],
        settings: [
          { key: "fast-decisions.consent", label: "Privacy & consent", keywords: "consent privacy share" },
          { key: "fast-decisions.key", label: "TypeSafe API key", keywords: "api key keychain" },
          { key: "fast-decisions.act", label: en["fastDecisions.act.title"], keywords: "act tighten borderline" },
          { key: "fast-decisions.points", label: "Decision points", keywords: "mode small large model role" },
        ],
      },
      {
        id: "environments",
        label: en["environments.page.label"],
        summary: en["environments.page.summary"],
        keywords: "environments production prod staging qa dev local ssh hosts kubernetes kubectl context database db server label read-only redacted access remembered approvals always allow always refuse decisions shape orchestrator remove",
        settings: [
          { key: "environments.labels", label: "Where each server, cluster and database runs", keywords: "label production staging dev ssh kubernetes database read-only redacted" },
          { key: "environments.remembered", label: en["approvalMemory.title"], keywords: "remembered approvals always allow always refuse shape remove" },
        ],
      },
      {
        id: "net-hosts",
        label: en["netHosts.page.label"],
        summary: en["netHosts.page.summary"],
        keywords: "sites secrets hosts curl wget token api key approved allow remember revoke cookie redirect sign in warn block list caller network",
        settings: [
          { key: "net-hosts.approved", label: en["netHosts.approved"], keywords: "secrets token api key allow revoke" },
          { key: "net-hosts.listed", label: en["netHosts.listed"], keywords: "caller warn block list" },
          { key: "net-hosts.local-servers", label: en["localServer.title"], keywords: "local server listen port localhost" },
        ],
      },
      {
        id: "design-budget",
        label: en["designBudget.page.label"],
        summary: en["designBudget.page.summary"],
        keywords: "juice budget credits spend design designer month limit ask approve automation",
        settings: [{ key: "design-budget.limit", label: "Monthly design budget", keywords: "juice credits spend limit month" }],
      },
      {
        id: "prompts",
        label: en["prompts.page.label"],
        summary: en["prompts.page.summary"],
        keywords: "prompts prompt templates system instructions role action plan implement fix test review docs triage acceptance developer tester architect senior writer edit reset override project built-in",
        settings: [
          { key: "prompts.edit", label: "Edit the prompt a kind of work starts from", keywords: "template instructions role action" },
          { key: "prompts.reset", label: "Reset a prompt to the built-in one", keywords: "reset built-in" },
        ],
      },
    ],
  },
  {
    id: "projects",
    label: en["project.projects"],
    icon: "branch",
    group: "Work",
    pages: [
      {
        id: "projects",
        label: en["project.yours"],
        summary: "The repositories Tamma knows about.",
        keywords: "repositories repos projects workspace",
        settings: [
          { key: "project.add", label: en["project.add"], keywords: "new repository folder" },
          { key: "project.rename", label: "Rename a project" },
          { key: "project.remove", label: "Remove a project" },
          { key: "project.tamma-model", label: "Model Tamma uses in each project", keywords: "chat model per project" },
        ],
      },
      {
        id: "worktrees",
        label: "Git & worktrees",
        summary: "The working copies Tamma has created, with their branches.",
        keywords: "git worktrees working copies branches checkout gitignore hygiene",
        settings: [{ key: "project.worktrees", label: "Working copies", keywords: "worktrees branches" }],
      },
    ],
  },
  {
    id: "connectors",
    label: "Connectors",
    icon: "route",
    group: "Work",
    pages: [
      {
        id: "main",
        label: "Connectors",
        summary: "GitHub, Linear and Jira accounts, branch stacks and publishing.",
        keywords: "github gitlab gitea linear jira sync issues connectors",
        settings: [
          { key: "connectors.accounts", label: en["connectors.accounts.title"], keywords: "github linear jira accounts" },
          { key: "connectors.stacks", label: en["connectors.stacks.title"], keywords: "stacks branches" },
          { key: "connectors.publish", label: en["connectors.publish.title"], keywords: "publish lawh" },
        ],
      },
      {
        // The one place for the MCP servers the person adds to Tamma; agents reach them
        // only through Tamma's own `tamma` server.
        id: "mcp-servers",
        label: en["mcp.page.label"],
        summary: en["mcp.page.summary"],
        keywords: "mcp model context protocol servers tools stdio http sse oauth mcpservers json import claude cursor",
        settings: [
          { key: "mcp.servers", label: en["mcp.title"], keywords: "add edit remove enable disable test" },
          { key: "mcp.import", label: en["mcp.import.title"], keywords: "json paste mcpservers claude cursor vs code" },
          { key: "mcp.secrets", label: "Keys for MCP servers", keywords: "env headers secret keychain 1password reference token" },
          { key: "mcp.oauth", label: "Sign in to an MCP server", keywords: "oauth browser login" },
        ],
      },
    ],
  },
  {
    id: "devices",
    label: "Mobile devices",
    icon: "smartphone",
    group: "Work",
    pages: [
      {
        id: "devices",
        label: "Paired devices",
        summary: "Pair a phone, approve pairing requests and remove devices.",
        keywords: "mobile phone companion qr pair approve revoke devices",
        settings: [
          { key: "devices.pair", label: en["devices.pair.heading"], keywords: "qr code companion" },
          { key: "devices.list", label: "Paired devices", keywords: "remove revoke" },
        ],
      },
      {
        id: "connection",
        label: "Connection",
        summary: "How phones reach this computer.",
        keywords: "mobile lan relay remote network transport connection",
        settings: [{ key: "devices.transport", label: "How phones connect", keywords: "lan relay network" }],
      },
    ],
  },
  {
    id: "notifications",
    label: "Notifications",
    icon: "message",
    group: "App",
    pages: [
      {
        id: "main",
        label: "Notifications",
        summary: "How much is announced, and a preview of each level.",
        keywords: "announcements screen reader accessibility quiet verbose",
        settings: [
          { key: "notifications.verbosity", label: en["prefs.verbosity"], keywords: "announcements quiet verbose" },
          { key: "notifications.preview", label: en["prefs.previewLevel"], keywords: "preview sample" },
        ],
      },
    ],
  },
  {
    id: "updates",
    label: "Updates",
    icon: "refresh",
    group: "App",
    pages: [
      {
        id: "main",
        label: "Updates",
        summary: "The installed version and new releases.",
        keywords: "update version release download restart",
        settings: [
          { key: "updates.check", label: "Check for updates", keywords: "new release download restart" },
          { key: "updates.auto-check", label: en["updates.autoCheck"], keywords: "automatic daily background check" },
        ],
      },
    ],
  },
  {
    id: "appearance",
    label: "Appearance",
    icon: "sun",
    group: "App",
    pages: [
      {
        id: "theme",
        label: "Theme & language",
        summary: "Light, dark or high contrast, and the interface language.",
        keywords: "dark light high contrast system locale arabic english rtl",
        settings: [
          { key: "appearance.theme", label: en["prefs.theme"], keywords: "dark light high contrast system" },
          { key: "appearance.language", label: en["prefs.language"], keywords: "locale arabic english" },
        ],
      },
      {
        id: "window",
        label: "Window & panels",
        summary: "What happens when the window closes and when panels open by themselves.",
        keywords: "close background quit welcome",
        settings: [
          { key: "window.keep-running", label: en["app.keepOnClose"], keywords: "background quit close" },
          { key: "window.auto-open", label: "Open the side panel by itself", keywords: "auto open right pane side panel" },
          { key: "window.diff-pr-tab", label: en["prefs.showDiffPrTab"], keywords: "diff pr tab right pane overview checkpoints ci" },
        ],
      },
    ],
  },
  {
    id: "keybindings",
    label: "Keyboard shortcuts",
    icon: "command",
    group: "App",
    pages: [
      {
        id: "main",
        label: "Keyboard shortcuts",
        summary: "Change any shortcut. Conflicts are refused and every change can be reset.",
        keywords: "keybindings hotkeys keyboard rebind",
        settings: [{ key: "keybindings.edit", label: "Change a shortcut", keywords: "rebind hotkey reset" }],
      },
    ],
  },
  {
    id: "storage",
    label: "Storage",
    icon: "layers",
    group: "App",
    pages: [
      {
        id: "main",
        label: "Storage",
        summary: "How much space each part of what Tamma keeps takes, and what can be cleared.",
        keywords: "storage disk space size full clear free cache logs worktrees events attachments artifacts checkpoints scratch temp sandbox cleanup",
        settings: [
          { key: "storage.usage", label: "Space Tamma uses", keywords: "disk size total" },
          { key: "storage.clear", label: "Clear what can be cleared", keywords: "free cache logs scratch cleanup" },
        ],
      },
    ],
  },
  {
    id: "tamma-ai",
    label: "Tamma AI",
    icon: "sparkles",
    group: "Advanced",
    pages: [
      {
        id: "connection",
        label: en["tammaAi.connection"],
        summary: "Your sign-in to the optional online planning service, and this computer's connection to it.",
        keywords: "account sign in cloud tamma ai optional register link github app updates webhooks events issues installation repositories privacy download data delete account web decisions hosted",
        settings: [
          { key: "tamma-ai.sign-in", label: "Sign in to Tamma AI", keywords: "account login plan" },
          { key: "tamma-ai.register", label: "Link or unlink this computer", keywords: "register link revoke disconnect" },
          { key: "tamma-ai.web-decisions", label: en["webDecisions.title"], keywords: "web hosted decisions opt in upload export delete data" },
          { key: "tamma-ai.github-updates", label: "GitHub updates", keywords: "github app webhooks events issues installation repositories connect disconnect" },
        ],
      },
      {
        id: "planning",
        label: en["tammaAi.mode"],
        summary: "Whether Tamma AI plans how work gets split up, which engine it uses, and runs waiting on you.",
        keywords: "planning free tamma ai mode workflow run engine full lite waits",
        settings: [
          { key: "tamma-ai.mode", label: "Plan with Tamma AI", keywords: "free paid mode" },
          { key: "tamma-ai.engine", label: en["tammaAi.engine"], keywords: "full lite engine" },
          { key: "tamma-ai.waits", label: "Runs waiting on an answer", keywords: "run waits questions" },
        ],
      },
    ],
  },
  {
    id: "advanced",
    label: "Advanced",
    icon: "sliders",
    group: "Advanced",
    pages: [
      {
        id: "file",
        label: "Configuration file",
        summary: "Edit the same configuration as text.",
        keywords: "toml power config text editor",
        settings: [{ key: "advanced.file", label: "Edit the configuration as text", keywords: "toml" }],
      },
      {
        id: "layers",
        label: "Where each value comes from",
        summary: "Which layer each value comes from, and a check of the whole configuration.",
        keywords: "layers provenance resolved built-in project desktop validate",
        settings: [
          { key: "advanced.layers", label: "Where each value comes from", keywords: "layers provenance" },
          { key: "advanced.validate", label: "Check this configuration", keywords: "validate" },
        ],
      },
      {
        id: "import",
        label: "Import an older setup",
        summary: "Bring projects, roles and settings from an older Tamma export.",
        keywords: "import legacy export v1 migrate",
        settings: [{ key: "advanced.import", label: "Import an older setup", keywords: "legacy export" }],
      },
      {
        id: "cli",
        label: "Command-line tool",
        summary: "Install the tamma command on your PATH to use it from any terminal.",
        keywords: "cli command line tool tools terminal path install tamma symlink git node npm gh",
        settings: [
          { key: "advanced.cli", label: "Install the tamma command", keywords: "cli terminal path" },
          { key: "advanced.system-tools", label: en["tool.system.title"], keywords: "git node npm gh missing install" },
        ],
      },
    ],
  },
  {
    id: "about",
    label: "About",
    icon: "info",
    group: "Advanced",
    pages: [
      {
        id: "main",
        label: "About",
        summary: "Which version of Tamma you are running.",
        keywords: "about build support privacy policy terms legal",
        settings: [
          { key: "about.version", label: "Version", keywords: "build" },
          { key: "about.service", label: "Background service details", keywords: "support service running connected" },
          { key: "about.legal", label: "Privacy policy and terms", keywords: "privacy terms legal" },
        ],
      },
    ],
  },
];

/** Experimental pages appended only when the host enabled their launch flag. */
const EXPERIMENTAL_SECTION_PAGES: Readonly<Partial<Record<SettingsSectionId, readonly SettingsPageDef[]>>> = {};

/** Section (and section/page) ids used by earlier versions; still accepted everywhere. */
const LEGACY_TARGETS: Readonly<Record<string, { section: SettingsSectionId; page?: string }>> = {
  general: { section: "appearance", page: "theme" },
  routing: { section: "automation", page: "autonomy" },
  providers: { section: "ai-accounts" },
  agents: { section: "automation" },
  git: { section: "projects" },
  "providers/task-models": { section: "ai-accounts", page: "roles" },
  "providers/work-roles": { section: "ai-accounts", page: "roles" },
  // Roles lived under Agents for a while.
  "agents/roles": { section: "ai-accounts", page: "roles" },
  "automation/roles": { section: "ai-accounts", page: "roles" },
  "git/projects": { section: "projects", page: "projects" },
  "advanced/presets": { section: "automation", page: "autonomy" },
  // Ask Tamma is now the "Describe a change…" box at the top of every page; its old link
  // stays in Advanced, where it lived.
  "advanced/assistant": { section: "advanced" },
  "tamma-ai/main": { section: "tamma-ai", page: "connection" },
};

export type LegacySettingsSection = "general" | "routing" | "providers" | "agents" | "git";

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
  const legacyPage = section && page ? LEGACY_TARGETS[`${section}/${page}`] : undefined;
  const legacy = legacyPage ?? (section ? LEGACY_TARGETS[section] : undefined);
  const def = sections.find((s) => s.id === (legacy?.section ?? section)) ?? sections[0]!;
  const wanted = legacyPage ? legacyPage.page : (page ?? legacy?.page);
  const pageDef = def.pages.find((p) => p.id === wanted) ?? def.pages[0]!;
  return { section: def.id, page: pageDef.id };
}

export interface SettingsSearchHit extends SettingsTarget {
  sectionLabel: string;
  pageLabel: string;
  /** The matching setting on that page, when the match was a single setting. */
  setting?: SettingDef;
}

const words = (query: string): string[] => query.trim().toLowerCase().split(/\s+/).filter(Boolean);

/**
 * Settings search across every page. A page matches when its section, label, summary or
 * keywords contain every word typed; a single setting matches when its own label or keywords
 * contain at least one of the words and the rest are found on the setting or its page.
 * Settings whose own label holds every word rank first, then pages, then other settings
 * (after T3 Code's ranked `searchSettings`, apps/web/src/components/settings/settingsSearch.ts).
 */
export function searchSettings(query: string, experimental: readonly string[] = []): SettingsSearchHit[] {
  const tokens = words(query);
  if (tokens.length === 0) return [];
  const ranked: { hit: SettingsSearchHit; rank: number; index: number }[] = [];
  let index = 0;
  for (const s of settingsSections(experimental)) {
    for (const p of s.pages) {
      const base = { section: s.id, page: p.id, sectionLabel: s.label, pageLabel: p.label };
      const pageHay = `${s.label} ${p.label} ${p.summary} ${p.keywords}`.toLowerCase();
      if (tokens.every((w) => pageHay.includes(w))) ranked.push({ hit: base, rank: 2, index: index++ });
      for (const setting of p.settings) {
        const label = setting.label.toLowerCase();
        const own = `${label} ${setting.keywords ?? ""}`;
        if (!tokens.some((w) => own.includes(w))) continue;
        if (!tokens.every((w) => own.includes(w) || pageHay.includes(w))) continue;
        const rank = tokens.every((w) => label.includes(w)) ? 3 : 1;
        ranked.push({ hit: { ...base, setting }, rank, index: index++ });
      }
    }
  }
  return ranked.sort((a, b) => b.rank - a.rank || a.index - b.index).map((r) => r.hit);
}

/** Every setting with the page that owns it, in Settings order. */
export function allSettings(experimental: readonly string[] = []): { section: SettingsSectionId; page: string; setting: SettingDef }[] {
  return settingsSections(experimental).flatMap((s) => s.pages.flatMap((p) => p.settings.map((setting) => ({ section: s.id, page: p.id, setting }))));
}
