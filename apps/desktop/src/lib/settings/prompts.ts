/**
 * Settings → Automation → Prompts: the role+action prompt library (copied from
 * Tamma's online service and pinned to one version), resolved through the
 * layers Tamma owns. `config.prompts` lists every entry with the layer that
 * answered: built in, the person's own edit on this computer, or an edit for
 * one project that Tamma keeps in its own settings. Files a repository
 * commits are never used for these prompts.
 */
import type { MessageKey } from "../i18n/catalog.en";

export type PromptSource = "builtin" | "user" | "project";

/**
 * Why an action runs on its role's general prompt although the library lists it: this
 * version of Tamma could not use its entry, or its file has not downloaded yet.
 */
export type PromptFallback = "refused" | "downloading";

const FALLBACKS: readonly PromptFallback[] = ["refused", "downloading"];

export interface PromptFrontMatter {
  variables: string[];
  enableTools?: boolean;
  maxTokens?: number;
  version?: number;
}

export interface PromptEntry {
  role: string;
  action: string;
  key: string;
  source: PromptSource;
  body: string;
  builtinBody: string;
  /** You edited it on this computer. */
  userOverride: boolean;
  /** It has an edit for the chosen project (kept by Tamma, not in the repository). */
  projectOverride: boolean;
  frontMatter: PromptFrontMatter;
  /** Workflow stages that use this prompt (`plan`, `implement`, …). */
  stages: string[];
  /** Set when the action uses its role's general prompt; `body` is that prompt. */
  fallback?: PromptFallback;
}

export interface PromptLibrary {
  commit: string;
  prompts: PromptEntry[];
}

const SOURCES: readonly PromptSource[] = ["builtin", "user", "project"];

const str = (v: unknown): string => (typeof v === "string" ? v : "");
const strs = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);

interface RawFrontMatter {
  variables?: unknown;
  enableTools?: unknown;
  maxTokens?: unknown;
  version?: unknown;
}

interface RawEntry {
  role?: unknown;
  action?: unknown;
  key?: unknown;
  source?: unknown;
  body?: unknown;
  builtin_body?: unknown;
  user_override?: unknown;
  project_override?: unknown;
  front_matter?: RawFrontMatter;
  stages?: unknown;
  fallback?: unknown;
}

export function parseEntry(raw: unknown): PromptEntry | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as RawEntry;
  const role = str(r.role);
  const action = str(r.action);
  const source = SOURCES.find((s) => s === r.source);
  if (!role || !action || !source) return null;
  const fm: RawFrontMatter = r.front_matter ?? {};
  const fallback = FALLBACKS.find((f) => f === r.fallback);
  return {
    role,
    action,
    key: str(r.key) || `roles/${role}/${action}`,
    source,
    body: str(r.body),
    builtinBody: str(r.builtin_body),
    userOverride: r.user_override === true,
    projectOverride: r.project_override === true,
    frontMatter: {
      variables: strs(fm.variables),
      ...(typeof fm.enableTools === "boolean" ? { enableTools: fm.enableTools } : {}),
      ...(typeof fm.maxTokens === "number" ? { maxTokens: fm.maxTokens } : {}),
      ...(typeof fm.version === "number" ? { version: fm.version } : {}),
    },
    stages: strs(r.stages),
    ...(fallback ? { fallback } : {}),
  };
}

export function parseLibrary(raw: unknown): PromptLibrary {
  const r = (raw ?? {}) as { commit?: unknown; prompts?: unknown };
  const prompts = (Array.isArray(r.prompts) ? r.prompts : []).map(parseEntry).filter((p): p is PromptEntry => p !== null);
  return { commit: str(r.commit), prompts };
}

/** Replaces one entry after an edit or reset. */
export function replaceEntry(list: PromptEntry[], next: PromptEntry): PromptEntry[] {
  return list.map((p) => (p.role === next.role && p.action === next.action ? next : p));
}

/** Stage order as the workflow runs. */
export const STAGE_ORDER = ["triage", "plan", "test", "implement", "review", "docs", "accept"] as const;

export const STAGE_KEY: Record<string, MessageKey> = {
  triage: "prompts.stage.triage",
  plan: "prompts.stage.plan",
  test: "prompts.stage.test",
  implement: "prompts.stage.implement",
  review: "prompts.stage.review",
  docs: "prompts.stage.docs",
  accept: "prompts.stage.accept",
};

export const FALLBACK_KEY: Record<PromptFallback, MessageKey> = {
  refused: "prompts.fallback.refused",
  downloading: "prompts.fallback.downloading",
};

export const SOURCE_KEY: Record<PromptSource, MessageKey> = {
  builtin: "prompts.source.builtin",
  user: "prompts.source.user",
  project: "prompts.source.project",
};

/** The entries workflow stages use, in stage order. */
export function stageEntries(list: readonly PromptEntry[]): PromptEntry[] {
  const rank = (p: PromptEntry) => Math.min(...p.stages.map((s) => STAGE_ORDER.indexOf(s as (typeof STAGE_ORDER)[number])).filter((i) => i >= 0), 99);
  return list.filter((p) => p.stages.length > 0).sort((a, b) => rank(a) - rank(b) || a.action.localeCompare(b.action));
}

/** Wire roles in the library, in first-seen order. */
export function roles(list: readonly PromptEntry[]): string[] {
  return [...new Set(list.map((p) => p.role))];
}

/** `senior_developer` → "Senior developer"; `code-review` → "Code review"; `_system` → "System". */
export function humanize(name: string): string {
  const words = name.replace(/^_+/, "").replace(/[_-]+/g, " ").trim();
  return words ? words[0]!.toUpperCase() + words.slice(1) : name;
}
