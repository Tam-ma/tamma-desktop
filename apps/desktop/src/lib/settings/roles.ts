/**
 * Roles: the canonical roles Tamma routes AI turns as, each with an ordered list of accounts
 * and models (`provider.roles.get` / `provider.roles.set`). The daemon lists only the roles the
 * active tier's implemented flows run turns as (`tier`: local, lite or full). The first available entry does the
 * work; when it runs out of quota, is unavailable or keeps failing, the next one takes over.
 *
 * Pure: parsing, keyboard and drag reordering, and the save payload. The page and the
 * first-run prompt share it.
 */
import { arr, obj, type SettingsEntry } from "../ipc/daemon-ops";
import type { ModelChoice } from "../config/settings-routing";

/** The 15 canonical roles in Settings order, the orchestrator first. Mirrors `tamma_core::roles::CanonicalRole::ALL`. */
export const ROLE_IDS = [
  "orchestrator",
  "product_owner",
  "developer",
  "devops",
  "sre",
  "tester",
  "architect",
  "reviewer",
  "pentester",
  "tech_writer",
  "ux_designer",
  "researcher",
  "dba",
  "scrum_master",
  "support",
] as const;
export type RoleId = (typeof ROLE_IDS)[number];

/** Tamma AI off (local), or the engine the brain settings choose. */
export const TIERS = ["local", "lite", "full"] as const;
export type Tier = (typeof TIERS)[number];

export interface RoleRules {
  allow: string[];
  deny: string[];
}

export interface RoleRow {
  id: RoleId;
  /** False when no ranking is saved yet (the suggested order is shown instead). */
  saved: boolean;
  entries: SettingsEntry[];
  rules: RoleRules | null;
}

/**
 * What Tamma suggests for one role, from the signed-in accounts and the models they list
 * (`suggested_by_role`). `specific` is false when nothing in its rule table fits: the entries
 * are then the signed-in order ("no specific suggestion").
 */
export interface RoleSuggestion {
  entries: SettingsEntry[];
  specific: boolean;
  /** The model family, e.g. "Opus 5.5". */
  label: string | null;
  /** One line on why, e.g. "Close behind Fable 5.2 at half the price". */
  reason: string | null;
}

export interface RolesView {
  revision: number;
  /** The tier whose roles are listed; null from a daemon that does not say. */
  tier: Tier | null;
  roles: RoleRow[];
  /** The signed-in order on each account's default model (the Chat account first). */
  suggested: SettingsEntry[];
  /** What is suggested for each role; a role without one falls back to `suggested`. */
  suggestedByRole: Partial<Record<RoleId, RoleSuggestion>>;
  /** Some role has no ranking yet: ask before the first run. */
  needsRanking: boolean;
  /** Kinds of work Tamma set up from the person's existing choices when it was upgraded, until they save. */
  setupNotice: RoleId[];
  /** Projects whose own order without a role the upgrade left unused (the roles decide), until they save. */
  unusedProjectOrders: string[];
  /** Signed-in accounts recently appended as the last fallback of saved roles (newest last). */
  appended: { instanceId: string; account: string; workRoles: RoleId[]; revision: number }[];
  /** Roles whose ranking the upgrade merged from several older steps' orders, each as saved, until they save. */
  merged: MergedRanking[];
}

/** Several older steps' orders (`from`: the older step's name) that became one role's ranking. */
export interface MergedRanking {
  role: RoleId;
  project: string | null;
  orders: { from: string; entries: SettingsEntry[] }[];
}

const entry = (v: unknown): SettingsEntry | null => {
  const o = obj(v);
  return typeof o["instance_id"] === "string" ? { instance_id: o["instance_id"], model: typeof o["model"] === "string" ? o["model"] : "" } : null;
};
const entries = (v: unknown): SettingsEntry[] => arr(v).flatMap((e) => entry(e) ?? []);
const strings = (v: unknown): string[] => arr(v).filter((s): s is string => typeof s === "string");

export function isRole(id: unknown): id is RoleId {
  return typeof id === "string" && (ROLE_IDS as readonly string[]).includes(id);
}

/**
 * The Roles page's former kinds of work that stand for exactly one canonical role, as
 * `tamma_core::roles::LEGACY` maps them. `lead` stood for two (product owner and researcher),
 * so it names none. A Map, so a name like "constructor" finds nothing.
 */
const FORMER_ROLES: ReadonlyMap<string, RoleId> = new Map([
  ["chat", "orchestrator"],
  ["writer", "tech_writer"],
]);

/**
 * The one canonical role a name stands for, however it is written ("Tech writer", "tech-writer"
 * and "tech_writer" are one), including the former names above. Null for any other name.
 */
export function canonicalRoleOf(name: string): RoleId | null {
  const id = name.trim().toLowerCase().replace(/[\s_-]+/g, "_");
  return isRole(id) ? id : (FORMER_ROLES.get(id) ?? null);
}

/** Reads `provider.roles.get`. Only the roles it lists are shown (unknown names are dropped), in the fixed order. */
export function parseRolesView(raw: unknown): RolesView {
  const o = obj(raw);
  const byId = new Map<RoleId, RoleRow>();
  for (const r of arr(o["roles"]).map(obj)) {
    if (!isRole(r["id"])) continue;
    const rules = r["rules"] && typeof r["rules"] === "object" ? { allow: strings(obj(r["rules"])["allow"]), deny: strings(obj(r["rules"])["deny"]) } : null;
    byId.set(r["id"], { id: r["id"], saved: r["saved"] === true, entries: entries(r["entries"]), rules });
  }
  const roles = ROLE_IDS.flatMap((id) => byId.get(id) ?? []);
  const byRole = obj(o["suggested_by_role"]);
  const suggestedByRole: Partial<Record<RoleId, RoleSuggestion>> = {};
  for (const id of ROLE_IDS) {
    if (!(id in byRole)) continue;
    const r = obj(byRole[id]);
    const text = (v: unknown) => (typeof v === "string" && v.trim() ? v : null);
    suggestedByRole[id] = { entries: entries(r["entries"]), specific: r["specific"] === true, label: text(r["label"]), reason: text(r["reason"]) };
  }
  return {
    revision: typeof o["revision"] === "number" ? o["revision"] : 0,
    tier: (TIERS as readonly unknown[]).includes(o["tier"]) ? (o["tier"] as Tier) : null,
    roles,
    suggested: entries(o["suggested"]),
    suggestedByRole,
    needsRanking: o["needs_ranking"] === true || roles.some((r) => !r.saved),
    setupNotice: arr(o["setup_notice"]).filter(isRole),
    unusedProjectOrders: strings(o["setup_unused_projects"]),
    appended: arr(o["appended"]).flatMap((raw) => {
      const a = obj(raw);
      if (typeof a["instance_id"] !== "string" || typeof a["revision"] !== "number") return [];
      const account = typeof a["account"] === "string" && a["account"] ? a["account"] : a["instance_id"];
      return [{ instanceId: a["instance_id"], account, workRoles: arr(a["work_roles"]).filter(isRole), revision: a["revision"] }];
    }),
    merged: arr(o["merged"]).flatMap((raw) => {
      const m = obj(raw);
      if (!isRole(m["role"])) return [];
      const orders = arr(m["orders"]).flatMap((o) => {
        const order = obj(o);
        return typeof order["from"] === "string" ? [{ from: order["from"], entries: entries(order["entries"]) }] : [];
      });
      return orders.length > 1 ? [{ role: m["role"], project: typeof m["project"] === "string" ? m["project"] : null, orders }] : [];
    }),
  };
}

export const entryKey = (e: SettingsEntry): string => `${e.instance_id}\u0000${e.model}`;

/** Moves one item; out-of-range targets clamp. Returns a new list. */
export function moveEntry<T>(list: readonly T[], from: number, to: number): T[] {
  const next = [...list];
  if (from < 0 || from >= next.length) return next;
  const target = Math.max(0, Math.min(next.length - 1, to));
  const [item] = next.splice(from, 1);
  next.splice(target, 0, item!);
  return next;
}

/**
 * Keyboard reordering for a focused entry: ↑/↓ move it one place, Home/End to the top or
 * bottom. Returns the new list and the entry's new index, or null when the key does nothing.
 */
export function reorderByKey<T>(list: readonly T[], index: number, key: string): { list: T[]; index: number } | null {
  const target = key === "ArrowUp" ? index - 1 : key === "ArrowDown" ? index + 1 : key === "Home" ? 0 : key === "End" ? list.length - 1 : null;
  if (target === null || target < 0 || target >= list.length || target === index) return null;
  return { list: moveEntry(list, index, target), index: target };
}

/**
 * Whether a role's allow / deny rules keep an entry out. Mirrors the hub
 * (`RoleModels::permits`): a rule names a provider (`claude`, `anthropic`), a provider's model
 * (`claude/opus`), a model id that already names its provider (`openai/gpt-5`), optionally
 * one account (`claude/opus#work`). An entry on the account's default model cannot be checked
 * against model rules, so any rule naming a model keeps it out.
 */
export function deniedByRules(
  rules: RoleRules | null,
  choice: Pick<ModelChoice, "provider" | "vendor" | "model" | "instance_id" | "defaultModel">,
): boolean {
  if (!rules) return false;
  const model = choice.model;
  if (model === "" && [...rules.allow, ...rules.deny].some((r) => r.includes("/"))) return true;
  const prefixes = [choice.vendor, choice.provider].filter((n): n is string => Boolean(n));
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  const matches = (rule: string) => {
    const hash = rule.indexOf("#");
    const base = hash < 0 ? rule : rule.slice(0, hash);
    const account = hash < 0 ? null : rule.slice(hash + 1);
    if (account?.endsWith("#default")) {
      const id = account.slice(0, -"#default".length);
      return same(id, choice.instance_id) && choice.defaultModel === model && prefixes.some((p) => base === `${p}/default`);
    }
    if (account !== null && !same(account, choice.instance_id)) return false;
    if (prefixes.some((p) => base === p || base === `${p}/${model}`)) return true;
    return model.includes("/") && (base === model || base === model.slice(0, model.indexOf("/")));
  };
  if (rules.deny.some(matches)) return true;
  return rules.allow.length > 0 && !rules.allow.some(matches);
}

/** What is suggested for a role: its own suggestion, else the signed-in order. */
export function suggestionFor(view: Pick<RolesView, "suggested" | "suggestedByRole">, role: RoleId): RoleSuggestion {
  return view.suggestedByRole[role] ?? { entries: [...view.suggested], specific: false, label: null, reason: null };
}

/**
 * What a role will use: what is saved for it (even when only some of its steps had an order),
 * else what is suggested for it.
 */
export function effectiveEntries(row: RoleRow, suggested: readonly SettingsEntry[]): SettingsEntry[] {
  return row.entries.length ? [...row.entries] : [...suggested];
}

/**
 * The `roles_set` payload that saves every role without a ranking: the order already shown
 * for it, else its suggestion. A role with a saved
 * ranking is never in it.
 */
export function suggestedRankings(view: RolesView): { role: RoleId; entries: SettingsEntry[] }[] {
  return view.roles.flatMap((r) => {
    if (r.saved) return [];
    const entries = effectiveEntries(r, suggestionFor(view, r.id).entries);
    return entries.length ? [{ role: r.id, entries }] : [];
  });
}

/** Whether some role without a ranking has something to suggest. */
export function hasSuggestions(view: RolesView): boolean {
  return suggestedRankings(view).length > 0;
}

const sameRules = (a: RoleRules | null, b: RoleRules | null | undefined): boolean =>
  JSON.stringify(a ?? { allow: [], deny: [] }) === JSON.stringify(b ?? a ?? { allow: [], deny: [] });

/** The choice an entry names, if that account is still signed in with that model. */
export function choiceFor(entry: SettingsEntry, choices: readonly ModelChoice[]): ModelChoice | undefined {
  return choices.find((c) => c.instance_id === entry.instance_id && c.model === entry.model);
}

/** The signed-in accounts, once each, in the order they are listed. */
export function accountChoices(choices: readonly ModelChoice[]): { instance_id: string; label: string }[] {
  const seen = new Map<string, string>();
  for (const c of choices) if (!seen.has(c.instance_id)) seen.set(c.instance_id, accountName(c, choices));
  return [...seen].map(([instance_id, label]) => ({ instance_id, label }));
}

/**
 * The models an entry on `instanceId` can switch to: the account's own models, plus the one it
 * names now if the account no longer lists it. The account's default model (`""`) is left out
 * here (see [`defaultModelOffered`]). Models another entry of the same list
 * already uses on that account are left out too, so a list never holds the same entry twice.
 */
export function modelOptions(
  instanceId: string,
  choices: readonly ModelChoice[],
  list: readonly SettingsEntry[] = [],
  keep?: string,
): string[] {
  const taken = new Set(list.filter((e) => e.instance_id === instanceId && e.model !== keep).map((e) => e.model));
  const models = choices.filter((c) => c.instance_id === instanceId && c.model !== "").map((c) => c.model);
  if (keep && !models.includes(keep)) models.unshift(keep);
  return [...new Set(models)].filter((m) => !taken.has(m));
}

/**
 * Whether the picker offers the account's default model (`""`) for the entry using `keep`: only
 * an account that has one (a subscription; Tamma refuses an empty model for the others), and
 * only when no other entry of the list already uses it.
 */
export function defaultModelOffered(
  instanceId: string,
  choices: readonly ModelChoice[],
  list: readonly SettingsEntry[] = [],
  keep?: string,
): boolean {
  if (keep === "") return true;
  const hasDefault = choices.some((c) => c.instance_id === instanceId && c.model === "");
  return hasDefault && !list.some((e) => e.instance_id === instanceId && e.model === "");
}

/** Changes the model of the entry at `index` in place: same position, same account. `""` is the account's default model. */
export function setEntryModel(list: readonly SettingsEntry[], index: number, model: string): SettingsEntry[] {
  return list.map((e, i) => (i === index ? { instance_id: e.instance_id, model } : e));
}

/** "Claude Code (work)"; an entry whose account is gone shows its id. */
export function accountName(entry: Pick<SettingsEntry, "instance_id">, choices: readonly ModelChoice[]): string {
  return choices.find((c) => c.instance_id === entry.instance_id)?.accountLabel ?? entry.instance_id;
}

/** "Claude Code (work) · sonnet"; an entry whose account is gone shows its id. */
export function entryLabel(entry: SettingsEntry, choices: readonly ModelChoice[], defaultModel: string): string {
  return `${accountName(entry, choices)} · ${entry.model || defaultModel}`;
}

/**
 * Roles to save: a list that differs from what is saved, a role not saved yet once it has
 * entries, and changed allow / deny rules.
 */
export function changedRoles(
  view: RolesView,
  draft: Readonly<Partial<Record<RoleId, readonly SettingsEntry[]>>>,
  rules: Readonly<Partial<Record<RoleId, RoleRules>>> = {},
): { role: RoleId; entries: SettingsEntry[]; rules?: RoleRules }[] {
  return view.roles.flatMap((row) => {
    const list = draft[row.id] ?? [];
    const sameList = list.length === row.entries.length && list.every((e, i) => entryKey(e) === entryKey(row.entries[i]!));
    const rulesChanged = !sameRules(row.rules, rules[row.id]);
    // A role the upgrade set up or merged (or any role while it notes a project's unused
    // order) is pending until the person saves: saving keeps them and retires the note.
    const noted = view.setupNotice.includes(row.id) || view.unusedProjectOrders.length > 0 || view.merged.some((m) => m.role === row.id);
    const pending = !row.saved || (noted && list.length > 0);
    if (!pending && sameList && !rulesChanged) return [];
    // A role with no ranking yet and nothing in its list has nothing to save. (A saved role
    // emptied out is sent so the save can refuse it.)
    if (!row.saved && list.length === 0) return [];
    return [{ role: row.id, entries: [...list], ...(rulesChanged ? { rules: { ...rules[row.id]! } } : {}) }];
  });
}

/** Catalog keys of a role's name and one-line help. */
export const roleNameKey = (id: RoleId) => `roles.${id}` as const;
export const roleHelpKey = (id: RoleId) => `roles.${id}.help` as const;
