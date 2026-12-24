/**
 * The Settings map (docs/design/DESKTOP-VISUAL-SYSTEM.md §5.5): every
 * configuration surface in the app, as section → page. Settings is the single
 * home for configuration; quick controls elsewhere (status bar, title bar,
 * welcome) read and write the same values and link back here.
 *
 * Each page is sized to fit one window without a long scroll, so big panels
 * are split across pages instead of stacked.
 */
import type { IconName } from "../components/primitives/Icon.svelte";
import { CATALOGS, i18n, type MessageKey } from "../i18n/i18n.svelte";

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
  readonly id: string;
  readonly label: string;
  /** One sentence under the page title. */
  readonly summary: string;
  /** Extra words the settings search matches (lower case). */
  readonly keywords: string;
}

export interface SettingsSectionDef {
  readonly id: SettingsSectionId;
  readonly label: string;
  icon: IconName;
  group: "Work" | "App" | "Advanced";
  pages: readonly SettingsPageDef[];
}

/** One section of the map. Its texts are read from the catalog each time, so they follow the language. */
function section(id: SettingsSectionId, icon: IconName, group: SettingsSectionDef["group"], pages: readonly string[]): SettingsSectionDef {
  return {
    id,
    icon,
    group,
    get label() {
      return i18n.t(`settings.section.${id}`);
    },
    pages: pages.map((page) => {
      const key = `settings.page.${id}.${page}`;
      return {
        id: page,
        get label() {
          return i18n.t(key as MessageKey);
        },
        get summary() {
          return i18n.t(`${key}.summary` as MessageKey);
        },
        get keywords() {
          return i18n.t(`${key}.keywords` as MessageKey);
        },
      };
    }),
  };
}

export const SETTINGS_SECTIONS: readonly SettingsSectionDef[] = [
  section("providers", "cpu", "Work", ["accounts", "fallback", "task-models", "roles"]),
  section("git", "branch", "Work", ["projects", "worktrees"]),
  section("connectors", "route", "Work", ["main"]),
  section("agents", "threads", "Work", ["autonomy", "approvals", "messaging"]),
  section("devices", "smartphone", "Work", ["devices", "connection"]),
  section("notifications", "message", "App", ["main"]),
  section("updates", "refresh", "App", ["main"]),
  section("appearance", "sun", "App", ["theme", "window"]),
  section("keybindings", "command", "App", ["main"]),
  section("advanced", "sliders", "Advanced", ["presets", "file", "layers", "assistant"]),
  section("tamma-ai", "sparkles", "Advanced", ["main"]),
  section("about", "info", "Advanced", ["main"]),
];

/** Section ids used before the two-level map; still accepted everywhere. */
const LEGACY_TARGETS: Readonly<Record<string, { section: SettingsSectionId; page: string }>> = {
  general: { section: "appearance", page: "theme" },
  projects: { section: "git", page: "projects" },
  routing: { section: "advanced", page: "presets" },
};

export type LegacySettingsSection = "general" | "projects" | "routing";

export interface SettingsTarget {
  section: SettingsSectionId;
  page: string;
}

export function settingsSection(id: SettingsSectionId): SettingsSectionDef {
  const found = SETTINGS_SECTIONS.find((s) => s.id === id);
  if (!found) throw new Error(`unknown settings section: ${id}`);
  return found;
}

/** Resolve a section (new or legacy id) and optional page to a real page. Unknown values fall back to the first page. */
export function resolveSettingsTarget(section: string | undefined, page?: string | null): SettingsTarget {
  const legacy = section ? LEGACY_TARGETS[section] : undefined;
  const def = SETTINGS_SECTIONS.find((s) => s.id === (legacy?.section ?? section)) ?? SETTINGS_SECTIONS[0]!;
  const wanted = page ?? legacy?.page;
  const pageDef = def.pages.find((p) => p.id === wanted) ?? def.pages[0]!;
  return { section: def.id, page: pageDef.id };
}

export interface SettingsSearchHit extends SettingsTarget {
  sectionLabel: string;
  pageLabel: string;
}

/** Every page whose section, label, summary or keywords contain all the words typed. */
export function searchSettings(query: string): SettingsSearchHit[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const hits: SettingsSearchHit[] = [];
  for (const s of SETTINGS_SECTIONS) {
    for (const p of s.pages) {
      // The English words keep matching in every language, so a term from the docs still finds its page.
      const english = [`settings.section.${s.id}`, `settings.page.${s.id}.${p.id}`, `settings.page.${s.id}.${p.id}.summary`, `settings.page.${s.id}.${p.id}.keywords`].map((key) => CATALOGS.en[key as MessageKey] ?? "");
      const hay = `${s.label} ${p.label} ${p.summary} ${p.keywords} ${english.join(" ")}`.toLowerCase();
      if (words.every((w) => hay.includes(w))) hits.push({ section: s.id, page: p.id, sectionLabel: s.label, pageLabel: p.label });
    }
  }
  return hits;
}
