import type { ModelChoice } from "./settings-routing";
/**
 * Config Studio model (Story D9-4 AC3/AC5): batteries-included presets, a
 * two-way TOML projection for Power Mode, schema validation with line numbers,
 * a structural diff, and the "Simulate Routing" dry run. Pure — no IO — so the
 * Simple and Power editors, and tests all share one truth.
 */
import type { FailoverReason, ModelTier, ProviderAccount } from "../ipc/types";

export const TASK_KINDS = ["research", "clarity", "planning", "testing", "coding", "review", "debug", "chat", "docs"] as const;
export type TaskKind = (typeof TASK_KINDS)[number];

export const ROLES = ["orc", "researcher", "analyst", "architect", "coder", "reviewer", "tester", "debugger", "writer"] as const;
export type Role = (typeof ROLES)[number];

/** Which role normally executes each task kind (used by the simulator default). */
export const TASK_ROLE: Record<TaskKind, Role> = {
  research: "researcher",
  clarity: "analyst",
  planning: "architect",
  testing: "tester",
  coding: "coder",
  review: "reviewer",
  debug: "debugger",
  chat: "orc",
  docs: "writer",
};

export const PRESET_IDS = ["balanced-75", "multi-sub", "strict-review", "full-auto"] as const;
export type PresetId = (typeof PRESET_IDS)[number];

export interface StudioConfig {
  preset: PresetId | "custom";
  autonomy: number;
  switching: {
    /** Try compatible models in the same tier before the next priority. */
    autoWithinTier: boolean;
    /** Switch back to the primary when `PROVIDER.QUOTA.RECOVERED` fires. */
    autoReturnOnRecovery: boolean;
    /** Fail over once an account's live usage reaches this percentage. */
    failoverAtPct: number;
  };
  review: { humanOnBreaking: boolean; minApprovals: number };
  /** Ordered model priority per task kind (`provider/model`). */
  tasks: Record<TaskKind, string[]>;
  /** Allow/deny chips per role. Entries are a provider (`zhipu`) or a model id. */
  roles: Record<Role, { allow: string[]; deny: string[] }>;
}

export interface ModelInfo {
  id: string;
  label: string;
}

/** Display labels for model identifiers used in routing presets. */
export const MODEL_CATALOG: readonly ModelInfo[] = [
  { id: "anthropic/claude-opus", label: "Claude Opus" },
  { id: "anthropic/claude-sonnet", label: "Claude Sonnet" },
  { id: "openai/gpt-5-codex", label: "GPT-5 Codex" },
  { id: "google/gemini-pro", label: "Gemini Pro" },
  { id: "moonshot/kimi-k2", label: "Kimi K2" },
  { id: "zhipu/glm-4.6", label: "GLM 4.6" },
  { id: "astra/astra-6.2", label: "Astra 6.2" },
  { id: "sol/sol-1", label: "Sol 1" },
];

export function modelLabel(id: string): string {
  return MODEL_CATALOG.find((m) => m.id === id)?.label ?? id;
}

export function providerOf(model: string): string {
  const i = model.indexOf("/");
  return i === -1 ? model : model.slice(0, i);
}

export const PRESET_META: Record<PresetId, { label: string; blurb: string }> = {
  "balanced-75": { label: "Balanced 75", blurb: "Dial 75. Switch to a different provider at 90% usage and return when the preferred provider recovers." },
  "multi-sub": { label: "Multi-Sub Optimizer", blurb: "Switch to a different provider at 85% usage." },
  "strict-review": { label: "Strict Review", blurb: "Dial 70, 2 approvals, cross-provider review, humans on breaking changes." },
  "full-auto": { label: "Full Auto", blurb: "Dial 100. Always-escalate actions still ask — that floor never moves." },
};

function emptyRoles(): StudioConfig["roles"] {
  return Object.fromEntries(ROLES.map((r) => [r, { allow: [] as string[], deny: [] as string[] }])) as StudioConfig["roles"];
}

export function presetConfig(id: PresetId): StudioConfig {
  const base: StudioConfig = {
    preset: id,
    autonomy: 75,
    switching: { autoWithinTier: true, autoReturnOnRecovery: true, failoverAtPct: 90 },
    review: { humanOnBreaking: true, minApprovals: 1 },
    tasks: {
      research: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
      clarity: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
      planning: ["anthropic/claude-opus", "openai/gpt-5-codex", "google/gemini-pro"],
      testing: ["moonshot/kimi-k2", "anthropic/claude-sonnet"],
      coding: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "moonshot/kimi-k2"],
      review: ["openai/gpt-5-codex", "anthropic/claude-opus"],
      debug: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "moonshot/kimi-k2"],
      chat: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
      docs: ["google/gemini-pro", "anthropic/claude-sonnet"],
    },
    roles: emptyRoles(),
  };
  switch (id) {
    case "balanced-75":
      return base;
    case "multi-sub":
      return {
        ...base,
        autonomy: 80,
        switching: { autoWithinTier: true, autoReturnOnRecovery: true, failoverAtPct: 85 },
        tasks: {
          research: ["google/gemini-pro", "anthropic/claude-sonnet", "openai/gpt-5-codex"],
          clarity: ["google/gemini-pro", "anthropic/claude-sonnet", "openai/gpt-5-codex"],
          planning: ["anthropic/claude-opus", "google/gemini-pro", "openai/gpt-5-codex"],
          testing: ["zhipu/glm-4.6", "moonshot/kimi-k2", "anthropic/claude-sonnet"],
          coding: ["openai/gpt-5-codex", "anthropic/claude-sonnet", "moonshot/kimi-k2", "zhipu/glm-4.6"],
          review: ["anthropic/claude-opus", "google/gemini-pro"],
          debug: ["openai/gpt-5-codex", "anthropic/claude-sonnet", "moonshot/kimi-k2"],
          chat: ["anthropic/claude-sonnet", "google/gemini-pro", "openai/gpt-5-codex"],
          docs: ["google/gemini-pro", "moonshot/kimi-k2"],
        },
      };
    case "strict-review": {
      const roles = emptyRoles();
      roles.reviewer = { allow: ["openai", "google"], deny: [] };
      roles.coder = { allow: [], deny: ["zhipu"] };
      return {
        ...base,
        autonomy: 70,
        switching: { autoWithinTier: false, autoReturnOnRecovery: true, failoverAtPct: 90 },
        review: { humanOnBreaking: true, minApprovals: 2 },
        tasks: { ...base.tasks, review: ["openai/gpt-5-codex", "google/gemini-pro"] },
        roles,
      };
    }
    case "full-auto":
      return {
        ...base,
        autonomy: 100,
        switching: { autoWithinTier: true, autoReturnOnRecovery: true, failoverAtPct: 95 },
        review: { humanOnBreaking: false, minApprovals: 1 },
      };
  }
}

export const DEFAULT_CONFIG: StudioConfig = presetConfig("balanced-75");

export function cloneConfig(c: StudioConfig): StudioConfig {
  return JSON.parse(JSON.stringify(c)) as StudioConfig;
}

export type ConfigSection = "general" | "switching" | "review" | "tasks" | "roles";

/** One-click "Reset to Default" for a section, against the active preset. */
export function resetSection(config: StudioConfig, section: ConfigSection): StudioConfig {
  const def = presetConfig(config.preset === "custom" ? "balanced-75" : config.preset);
  const next = cloneConfig(config);
  switch (section) {
    case "general":
      next.autonomy = def.autonomy;
      break;
    case "switching":
      next.switching = def.switching;
      break;
    case "review":
      next.review = def.review;
      break;
    case "tasks":
      next.tasks = def.tasks;
      break;
    case "roles":
      next.roles = def.roles;
      break;
  }
  return markCustom(next);
}

/** A config edited away from its preset becomes `custom`. */
export function markCustom(c: StudioConfig): StudioConfig {
  if (c.preset === "custom") return c;
  return sameConfig({ ...c }, presetConfig(c.preset)) ? c : { ...c, preset: "custom" };
}

export function sameConfig(a: StudioConfig, b: StudioConfig): boolean {
  return JSON.stringify(flatten(a)) === JSON.stringify(flatten(b));
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

export interface ConfigIssue {
  path: string;
  message: string;
  /** 1-based TOML line, when the issue came from Power Mode text. */
  line?: number;
}

const MODEL_ID = /^[a-zA-Z0-9][a-zA-Z0-9_-]*\/[a-zA-Z0-9][a-zA-Z0-9._:/@-]*(?:#[a-zA-Z0-9_-]+(?:#default)?)?$/;
const PROVIDER_ID = /^[a-z0-9][a-z0-9_-]*$/;

function matchesEntry(model: string, entry: string): boolean {
  return entry === model || entry === model.split("#")[0] || entry === providerOf(model);
}

export function eligibleForRole(config: StudioConfig, role: Role, model: string, choice?: ModelChoice): string | null {
  const r = config.roles[role];
  const resolved = choice?.model || choice?.defaultModel;
  if (choice && !resolved && [...r.allow, ...r.deny].some(rule => rule.includes("/"))) return `unknown model for ${role}`;
  const keys = choice ? [choice.vendor, choice.provider ?? choice.vendor].map(prefix =>
    `${prefix}/${resolved ?? ""}#${choice.instance_id}`) : [model];
  if (choice && resolved?.includes("/")) keys.push(`${resolved}#${choice.instance_id}`);
  const matches = (rule: string) => keys.some(key => matchesEntry(key, rule))
    || Boolean(choice && resolved && resolved === choice.defaultModel
      && [choice.vendor, choice.provider].some(prefix => rule === `${prefix}/default#${choice.instance_id}#default`));
  if (r.deny.some(matches)) return `denied for ${role}`;
  if (r.allow.length > 0 && !r.allow.some(matches)) return `not in ${role} allow-list`;
  return null;
}

export function validateConfig(c: StudioConfig, choices?: ModelChoice[]): ConfigIssue[] {
  const issues: ConfigIssue[] = [];
  if (!Number.isInteger(c.autonomy) || c.autonomy < 0 || c.autonomy > 100) {
    issues.push({ path: "autonomy", message: "autonomy must be an integer from 0 to 100" });
  }
  const f = c.switching.failoverAtPct;
  if (!Number.isInteger(f) || f < 50 || f > 100) {
    issues.push({ path: "switching.failover_at_pct", message: "failover threshold must be an integer from 50 to 100" });
  }
  const a = c.review.minApprovals;
  if (!Number.isInteger(a) || a < 0 || a > 3) {
    issues.push({ path: "review.min_approvals", message: "min approvals must be 0–3" });
  }
  for (const kind of TASK_KINDS) {
    const list = c.tasks[kind];
    if (list.length === 0) issues.push({ path: `tasks.${kind}`, message: `${kind} needs at least one model` });
    for (const m of list) {
      if (!MODEL_ID.test(m)) issues.push({ path: `tasks.${kind}`, message: `"${m}" is not a provider/model id` });
    }
    if (new Set(list).size !== list.length) issues.push({ path: `tasks.${kind}`, message: `${kind} lists a model twice` });
    const role = TASK_ROLE[kind];
    if (list.length > 0 && list.every((m) => {
      // Structural validation (including TOML import) can run before accounts load.
      if (!choices && m.endsWith("#default")) return false;
      return eligibleForRole(c, role, m, choices?.find(choice => choice.key === m)) !== null;
    })) {
      issues.push({ path: `tasks.${kind}`, message: `no ${kind} model is eligible for the ${role} role` });
    }
  }
  for (const role of ROLES) {
    const { allow, deny } = c.roles[role];
    for (const e of [...allow, ...deny]) {
      if (!MODEL_ID.test(e) && !PROVIDER_ID.test(e)) {
        issues.push({ path: `roles.${role}`, message: `"${e}" is not a provider or model id` });
      }
    }
    const both = allow.filter((e) => deny.includes(e));
    if (both.length) issues.push({ path: `roles.${role}`, message: `${role} both allows and denies ${both.join(", ")}` });
  }
  return issues;
}

// ---------------------------------------------------------------------------
// TOML (Power Mode) — a strict subset: tables, strings, ints, bools, arrays
// ---------------------------------------------------------------------------

const q = (s: string) => `"${s.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
const arr = (xs: string[]) => `[${xs.map(q).join(", ")}]`;

export function toToml(c: StudioConfig): string {
  const lines = [
    "# Tamma Config Studio — desktop layer (resolved over Built-in → ~/.tamma → .tamma)",
    `preset = ${q(c.preset)}`,
    `autonomy = ${c.autonomy}`,
    "",
    "[switching]",
    `auto_within_tier = ${c.switching.autoWithinTier}`,
    `auto_return_on_recovery = ${c.switching.autoReturnOnRecovery}`,
    `failover_at_pct = ${c.switching.failoverAtPct}`,
    "",
    "[review]",
    `human_on_breaking = ${c.review.humanOnBreaking}`,
    `min_approvals = ${c.review.minApprovals}`,
    "",
    "[tasks]",
    ...TASK_KINDS.map((k) => `${k} = ${arr(c.tasks[k])}`),
  ];
  for (const role of ROLES) {
    const r = c.roles[role];
    if (r.allow.length === 0 && r.deny.length === 0) continue;
    lines.push("", `[roles.${role}]`, `allow = ${arr(r.allow)}`, `deny = ${arr(r.deny)}`);
  }
  return `${lines.join("\n")}\n`;
}

type TomlValue = string | number | boolean | string[];
type TomlTable = { [k: string]: TomlValue | TomlTable };

export interface TomlParse {
  data: TomlTable;
  /** `a.b.c` → 1-based line where it was defined. */
  lines: Record<string, number>;
  errors: ConfigIssue[];
}

function parseString(src: string, start: number): { value: string; end: number } | null {
  let out = "";
  for (let i = start + 1; i < src.length; i++) {
    const ch = src[i];
    if (ch === "\\") {
      const next = src[i + 1];
      if (next === '"' || next === "\\") out += next;
      else if (next === "n") out += "\n";
      else if (next === "t") out += "\t";
      else return null;
      i++;
    } else if (ch === '"') {
      return { value: out, end: i + 1 };
    } else {
      out += ch;
    }
  }
  return null;
}

function stripComment(line: string): string {
  let inStr = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "\\" && inStr) {
      i++;
    } else if (ch === '"') {
      inStr = !inStr;
    } else if (ch === "#" && !inStr) {
      return line.slice(0, i);
    }
  }
  return line;
}

function parseValue(raw: string): TomlValue | undefined {
  const v = raw.trim();
  if (v === "true") return true;
  if (v === "false") return false;
  if (/^-?\d+$/.test(v)) return Number(v);
  if (v.startsWith('"')) {
    const s = parseString(v, 0);
    return s && v.slice(s.end).trim() === "" ? s.value : undefined;
  }
  if (v.startsWith("[") && v.endsWith("]")) {
    const items: string[] = [];
    let rest = v.slice(1, -1).trimStart();
    while (rest) {
      if (!rest.startsWith('"')) return undefined;
      const s = parseString(rest, 0);
      if (!s) return undefined;
      items.push(s.value);
      rest = rest.slice(s.end).trimStart();
      if (!rest) break;
      if (!rest.startsWith(",")) return undefined;
      rest = rest.slice(1).trimStart();
    }
    return items;
  }
  return undefined;
}

const KEY = /^[A-Za-z0-9_-]+$/;

export function parseToml(text: string): TomlParse {
  const data: TomlTable = {};
  const lines: Record<string, number> = {};
  const errors: ConfigIssue[] = [];
  let table: TomlTable = data;
  let prefix = "";
  const src = text.split(/\r?\n/);
  for (let n = 0; n < src.length; n++) {
    const lineNo = n + 1;
    let line = stripComment(src[n] ?? "").trim();
    if (!line) continue;
    if (line.startsWith("[")) {
      const m = /^\[([A-Za-z0-9_.-]+)\]$/.exec(line);
      const path = m?.[1]?.split(".") ?? [];
      if (!m || path.some((p) => !KEY.test(p))) {
        errors.push({ path: "", line: lineNo, message: `invalid table header ${line}` });
        continue;
      }
      table = data;
      for (const p of path) {
        const next = table[p];
        if (next === undefined) {
          const t: TomlTable = {};
          table[p] = t;
          table = t;
        } else if (typeof next === "object" && !Array.isArray(next)) {
          table = next;
        } else {
          errors.push({ path: path.join("."), line: lineNo, message: `${p} is already a value` });
          break;
        }
      }
      prefix = `${path.join(".")}.`;
      lines[path.join(".")] = lineNo;
      continue;
    }
    // Multi-line arrays: keep reading until the bracket closes.
    if (/=\s*\[/.test(line) && !line.trimEnd().endsWith("]")) {
      while (n + 1 < src.length && !line.trimEnd().endsWith("]")) {
        n++;
        line += ` ${stripComment(src[n] ?? "").trim()}`;
      }
    }
    const eq = line.indexOf("=");
    if (eq === -1) {
      errors.push({ path: "", line: lineNo, message: `expected key = value` });
      continue;
    }
    const key = line.slice(0, eq).trim();
    if (!KEY.test(key)) {
      errors.push({ path: "", line: lineNo, message: `invalid key "${key}"` });
      continue;
    }
    const value = parseValue(line.slice(eq + 1));
    if (value === undefined) {
      errors.push({ path: prefix + key, line: lineNo, message: `invalid value for ${key}` });
      continue;
    }
    if (key in table) {
      errors.push({ path: prefix + key, line: lineNo, message: `duplicate key ${key}` });
      continue;
    }
    table[key] = value;
    lines[prefix + key] = lineNo;
  }
  return { data, lines, errors };
}

function isTable(v: unknown): v is TomlTable {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** Power Mode → config. Unknown keys and type errors are reported with lines. */
export function fromToml(text: string): { config: StudioConfig | null; issues: ConfigIssue[] } {
  const parsed = parseToml(text);
  const issues = [...parsed.errors];
  const at = (path: string) => parsed.lines[path];
  const base = cloneConfig(DEFAULT_CONFIG);
  const d = parsed.data;

  const want = <T extends TomlValue | TomlTable>(
    path: string,
    v: TomlValue | TomlTable | undefined,
    check: (x: unknown) => x is T,
    what: string,
  ): T | undefined => {
    if (v === undefined) return undefined;
    if (check(v)) return v;
    const line = at(path);
    issues.push(line === undefined ? { path, message: `${path} must be ${what}` } : { path, line, message: `${path} must be ${what}` });
    return undefined;
  };
  const isStr = (x: unknown): x is string => typeof x === "string";
  const isNum = (x: unknown): x is number => typeof x === "number";
  const isBool = (x: unknown): x is boolean => typeof x === "boolean";
  const isList = (x: unknown): x is string[] => Array.isArray(x);

  const known = new Set(["preset", "autonomy", "switching", "review", "tasks", "roles"]);
  for (const k of Object.keys(d)) {
    if (!known.has(k)) {
      const line = at(k);
      issues.push(line === undefined ? { path: k, message: `unknown key ${k}` } : { path: k, line, message: `unknown key ${k}` });
    }
  }

  const preset = want("preset", d["preset"], isStr, "a string");
  if (preset !== undefined) {
    if (preset === "custom" || (PRESET_IDS as readonly string[]).includes(preset)) base.preset = preset as StudioConfig["preset"];
    else issues.push({ path: "preset", line: at("preset") ?? 1, message: `unknown preset "${preset}"` });
  }
  const autonomy = want("autonomy", d["autonomy"], isNum, "an integer");
  if (autonomy !== undefined) base.autonomy = autonomy;

  const sw = want("switching", d["switching"], isTable, "a table");
  if (sw) {
    base.switching.autoWithinTier = want("switching.auto_within_tier", sw["auto_within_tier"], isBool, "true or false") ?? base.switching.autoWithinTier;
    base.switching.autoReturnOnRecovery =
      want("switching.auto_return_on_recovery", sw["auto_return_on_recovery"], isBool, "true or false") ?? base.switching.autoReturnOnRecovery;
    base.switching.failoverAtPct = want("switching.failover_at_pct", sw["failover_at_pct"], isNum, "an integer") ?? base.switching.failoverAtPct;
  }
  const rv = want("review", d["review"], isTable, "a table");
  if (rv) {
    base.review.humanOnBreaking = want("review.human_on_breaking", rv["human_on_breaking"], isBool, "true or false") ?? base.review.humanOnBreaking;
    base.review.minApprovals = want("review.min_approvals", rv["min_approvals"], isNum, "an integer") ?? base.review.minApprovals;
  }
  const tasks = want("tasks", d["tasks"], isTable, "a table");
  if (tasks) {
    for (const k of Object.keys(tasks)) {
      if (!(TASK_KINDS as readonly string[]).includes(k)) {
        issues.push({ path: `tasks.${k}`, line: at(`tasks.${k}`) ?? 1, message: `unknown task kind ${k}` });
        continue;
      }
      const list = want(`tasks.${k}`, tasks[k], isList, "an array of model ids");
      if (list) base.tasks[k as TaskKind] = list;
    }
  }
  const roles = want("roles", d["roles"], isTable, "a table");
  if (roles) {
    for (const r of Object.keys(roles)) {
      const t = roles[r];
      if (!(ROLES as readonly string[]).includes(r) || !isTable(t)) {
        issues.push({ path: `roles.${r}`, line: at(`roles.${r}`) ?? 1, message: `unknown role ${r}` });
        continue;
      }
      const allow = want(`roles.${r}.allow`, t["allow"], isList, "an array") ?? [];
      const deny = want(`roles.${r}.deny`, t["deny"], isList, "an array") ?? [];
      base.roles[r as Role] = { allow, deny };
    }
  }

  // Attach schema issues to the line that defines the offending key.
  for (const issue of validateConfig(base)) {
    const line = at(issue.path) ?? at(issue.path.split(".")[0] ?? "");
    issues.push(line === undefined ? issue : { ...issue, line });
  }
  return { config: issues.length === 0 ? base : null, issues };
}

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

export interface ConfigChange {
  path: string;
  before: string;
  after: string;
}

function flatten(c: StudioConfig): Record<string, string> {
  const out: Record<string, string> = {
    preset: c.preset,
    autonomy: String(c.autonomy),
    "switching.auto_within_tier": String(c.switching.autoWithinTier),
    "switching.auto_return_on_recovery": String(c.switching.autoReturnOnRecovery),
    "switching.failover_at_pct": String(c.switching.failoverAtPct),
    "review.human_on_breaking": String(c.review.humanOnBreaking),
    "review.min_approvals": String(c.review.minApprovals),
  };
  for (const k of TASK_KINDS) out[`tasks.${k}`] = c.tasks[k].join(" → ");
  for (const r of ROLES) {
    out[`roles.${r}.allow`] = c.roles[r].allow.join(", ");
    out[`roles.${r}.deny`] = c.roles[r].deny.join(", ");
  }
  return out;
}

export function diffConfig(a: StudioConfig, b: StudioConfig): ConfigChange[] {
  const fa = flatten(a);
  const fb = flatten(b);
  return Object.keys(fb)
    .filter((k) => fa[k] !== fb[k])
    .map((k) => ({ path: k, before: fa[k] || "∅", after: fb[k] || "∅" }));
}

// ---------------------------------------------------------------------------
// Simulate Routing (dry run)
// ---------------------------------------------------------------------------

export interface RouteStep {
  model: string;
  account: string | null;
  outcome: "selected" | "skipped";
  reason: string;
  viaTier: boolean;
}

export interface RouteResult {
  steps: RouteStep[];
  selected: { model: string; account: string } | null;
  /** Account the router would use with nothing exhausted. */
  primary: { model: string; account: string } | null;
  switchBack: string | null;
}

export interface SimulateInput {
  task: TaskKind;
  role?: Role;
  /** Accounts forced to 100% for the dry run (the "what if X hits its cap?"). */
  exhausted: readonly string[];
}

function candidates(config: StudioConfig, tiers: readonly ModelTier[], task: TaskKind): { model: string; viaTier: boolean }[] {
  const out: { model: string; viaTier: boolean }[] = [];
  const seen = new Set<string>();
  const push = (model: string, viaTier: boolean) => {
    if (seen.has(model)) return;
    seen.add(model);
    out.push({ model, viaTier });
  };
  const priority = config.tasks[task];
  for (const m of priority) {
    push(m, false);
    if (!config.switching.autoWithinTier) continue;
    const tier = tiers.find((t) => t.models.includes(m));
    for (const sib of tier?.models ?? []) if (!priority.includes(sib)) push(sib, true);
  }
  return out;
}

function walk(
  config: StudioConfig,
  accounts: readonly ProviderAccount[],
  tiers: readonly ModelTier[],
  task: TaskKind,
  role: Role,
  exhausted: ReadonlySet<string>,
  exhaustedCompany?: string,
): { steps: RouteStep[]; selected: RouteResult["selected"] } {
  const steps: RouteStep[] = [];
  const thresholdCompanies = new Set<string>();
  let firstAtThreshold: RouteStep | undefined;
  for (const { model, viaTier } of candidates(config, tiers, task)) {
    const denied = eligibleForRole(config, role, model);
    if (denied) {
      steps.push({ model, account: null, outcome: "skipped", reason: denied, viaTier });
      continue;
    }
    const serving = accounts.filter((a) => a.models.includes(model));
    if (serving.length === 0) {
      steps.push({ model, account: null, outcome: "skipped", reason: "no configured account serves this model", viaTier });
      continue;
    }
    for (const a of serving) {
      const pct = a.live.pct;
      if (exhausted.has(a.id)) {
        steps.push({ model, account: a.id, outcome: "skipped", reason: "simulated at 100% quota", viaTier });
      } else if (a.status === "exhausted" || a.status === "cooldown") {
        steps.push({ model, account: a.id, outcome: "skipped", reason: `account ${a.status}`, viaTier });
      } else if (a.subscriptionCompany && thresholdCompanies.has(a.subscriptionCompany)) {
        steps.push({ model, account: a.id, outcome: "skipped", reason: "earlier subscription still has quota", viaTier });
      } else if (pct !== null && pct >= config.switching.failoverAtPct && !(exhaustedCompany && a.subscriptionCompany === exhaustedCompany)) {
        if (a.subscriptionCompany) thresholdCompanies.add(a.subscriptionCompany);
        steps.push({ model, account: a.id, outcome: "skipped", reason: `live ${pct}% ≥ threshold ${config.switching.failoverAtPct}%`, viaTier });
        firstAtThreshold ??= steps.at(-1);
      } else {
        steps.push({ model, account: a.id, outcome: "selected", reason: viaTier ? "compatible model in the same tier" : "highest eligible priority", viaTier });
        return { steps, selected: { model, account: a.id } };
      }
    }
  }
  if (firstAtThreshold?.account) {
    firstAtThreshold.outcome = "selected";
    firstAtThreshold.reason = "first available account in order";
    return { steps, selected: { model: firstAtThreshold.model, account: firstAtThreshold.account } };
  }
  return { steps, selected: null };
}

export function simulateRouting(
  config: StudioConfig,
  accounts: readonly ProviderAccount[],
  tiers: readonly ModelTier[],
  input: SimulateInput,
): RouteResult {
  const role = input.role ?? TASK_ROLE[input.task];
  const primary = walk(config, accounts, tiers, input.task, role, new Set()).selected;
  const acct = accounts.find((a) => a.id === primary?.account);
  const exhausted = new Set(input.exhausted);
  const exhaustedCompany = acct && exhausted.has(acct.id) ? acct.subscriptionCompany : undefined;
  const { steps, selected } = walk(config, accounts, tiers, input.task, role, exhausted, exhaustedCompany);
  let switchBack: string | null = null;
  if (primary && selected && primary.account !== selected.account) {
    const next = accounts.find((a) => a.id === selected.account);
    if (acct?.subscriptionCompany && acct.subscriptionCompany === next?.subscriptionCompany) {
      switchBack = `Stays on ${selected.account} until it reaches its limit or you switch accounts.`;
      return { steps, selected, primary, switchBack };
    }
    const reset = acct?.live.resetsAt ? ` (window resets ${new Date(acct.live.resetsAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })})` : "";
    switchBack = config.switching.autoReturnOnRecovery
      ? `Auto switch-back to ${primary.account} on PROVIDER.QUOTA.RECOVERED${reset}.`
      : `Stays on ${selected.account} until you switch back manually (auto_return_on_recovery = false).`;
  }
  return { steps, selected, primary, switchBack };
}

export const FAILOVER_REASON_LABEL: Record<FailoverReason, string> = {
  preemptive: "Usage threshold reached",
  exhausted: "Reached its limit",
  recovered: "Limit reset · switched back",
  manual: "Manual switch",
  error: "Provider error",
};
