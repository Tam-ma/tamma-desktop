/**
 * Settings → Automation → Prompts: the role+action prompt library (copied from
 * Tamma's online service and pinned to one version), resolved through the
 * layers Tamma owns. `config.prompts` lists every entry with the layer that
 * answered: built in, the person's own edit on this computer, or an edit for
 * one project that Tamma keeps in its own settings. Files a repository
 * commits are never used for these prompts.
 *
 * The list carries no prompt text and comes in pages (each reply must fit
 * one IPC frame however many prompts the store holds); `config.prompt`
 * returns one prompt's text when its editor opens.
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
  /** sha256 of the text that answers, and its size in bytes. */
  digest: string;
  size: number;
  /** You edited it on this computer. */
  userOverride: boolean;
  /** It has an edit for the chosen project (kept by Tamma, not in the repository). */
  projectOverride: boolean;
  frontMatter: PromptFrontMatter;
  /** Workflow stages that use this prompt (`plan`, `implement`, …). */
  stages: string[];
  /** Set when the action uses its role's general prompt; `config.prompt` gives that prompt's text. */
  fallback?: PromptFallback;
}

/** One prompt with its text, for the editor (`config.prompt`). */
export interface PromptDetail extends PromptEntry {
  body: string;
}

export interface PromptLibrary {
  /** The prompt store's index version (`seq`), or `null` before one is downloaded. */
  seq: number | null;
  prompts: PromptEntry[];
}

/** Why the list could not be read whole, as a message key for the person's language. */
export class PromptListError extends Error {
  constructor(readonly key: MessageKey) {
    super(key);
  }
}

/** How many times the list starts over when the store changes while it is being read. */
const LIST_ATTEMPTS = 3;

/** One `config.prompts` page, and the cursor of the next (`null` on the last). */
export interface PromptPage extends PromptLibrary {
  nextAfter: string | null;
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
  digest?: unknown;
  size?: unknown;
  body?: unknown;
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
    digest: str(r.digest),
    size: typeof r.size === "number" ? r.size : 0,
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

/** A `config.prompt` reply, or `null` when it carries no usable text. */
export function parseDetail(raw: unknown): PromptDetail | null {
  const entry = parseEntry(raw);
  const r = raw as RawEntry | null;
  if (!entry || typeof r?.body !== "string" || !r.body.trim()) return null;
  return { ...entry, body: r.body };
}

export function parsePage(raw: unknown): PromptPage {
  const r = (raw ?? {}) as { seq?: unknown; prompts?: unknown; next_after?: unknown };
  const prompts = (Array.isArray(r.prompts) ? r.prompts : []).map(parseEntry).filter((p): p is PromptEntry => p !== null);
  const seq = typeof r.seq === "number" ? r.seq : null;
  return { seq, prompts, nextAfter: str(r.next_after) || null };
}

/**
 * Every page of `config.prompts`, asked for through `page(after)`. Pages from
 * two store versions would mix two lists, so a page of another version starts
 * the list over (a few times, then it is an error). A cursor that does not
 * move forward would ask for the same page forever, so it is an error.
 */
export async function loadLibrary(page: (after?: string) => Promise<unknown>): Promise<PromptLibrary> {
  for (let attempt = 0; attempt < LIST_ATTEMPTS; attempt++) {
    const read = await readPages(page);
    if (read) return read;
  }
  throw new PromptListError("prompts.listChanging");
}

/** The whole list from one store version, or `null` when the version changed on the way. */
async function readPages(page: (after?: string) => Promise<unknown>): Promise<PromptLibrary | null> {
  const first = parsePage(await page());
  const prompts = [...first.prompts];
  let after = first.nextAfter;
  while (after !== null) {
    const next = parsePage(await page(after));
    if (next.seq !== first.seq) return null;
    if (next.nextAfter !== null && next.nextAfter <= after) throw new PromptListError("prompts.listStuck");
    prompts.push(...next.prompts);
    after = next.nextAfter;
  }
  return { seq: first.seq, prompts };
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
