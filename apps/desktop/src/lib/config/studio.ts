/**
 * Config Studio model (Story D9-4 AC3/AC5): batteries-included presets, a
 * two-way TOML projection for Power Mode, schema validation with line numbers,
 * a structural diff, and the "Simulate Routing" dry run. Pure — no IO — so the
 * Simple and Power editors, and tests all share one truth.
 */
import type { FailoverReason, ModelTier, ProviderAccount } from "../ipc/types";
import { i18n } from "../i18n/i18n.svelte";
import type { MessageKey } from "../i18n/i18n.svelte";

export const TASK_KINDS = ["planning", "coding", "review", "testing", "docs"] as const;
export type TaskKind = (typeof TASK_KINDS)[number];

export const ROLES = ["orc", "architect", "coder", "reviewer", "tester", "writer"] as const;
export type Role = (typeof ROLES)[number];

/** Which role normally executes each task kind (used by the simulator default). */
export const TASK_ROLE: Record<TaskKind, Role> = {
  planning: "architect",
  coding: "coder",
  review: "reviewer",
  testing: "tester",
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

/** A role's name in the active language. */
export function roleLabel(role: Role): string {
  return i18n.t(`role.${role}`);
}

/** A kind of task's name in the active language. */
export function taskLabel(kind: TaskKind): string {
  return i18n.t(`task.${kind}`);
}

export function modelLabel(id: string): string {
  return MODEL_CATALOG.find((m) => m.id === id)?.label ?? id;
}

export function providerOf(model: string): string {
  const i = model.indexOf("/");
  return i === -1 ? model : model.slice(0, i);
}

/** Preset names and one-line descriptions, read from the catalog each time so they follow the language. */
export const PRESET_META: Record<PresetId, { readonly label: string; readonly blurb: string }> = Object.fromEntries(
  PRESET_IDS.map((id) => [
    id,
    {
      get label() {
        return i18n.t(`preset.${id}.label`);
      },
      get blurb() {
        return i18n.t(`preset.${id}.blurb`);
      },
    },
  ]),
) as Record<PresetId, { readonly label: string; readonly blurb: string }>;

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
      planning: ["anthropic/claude-opus", "openai/gpt-5-codex", "google/gemini-pro"],
      coding: ["anthropic/claude-sonnet", "openai/gpt-5-codex", "moonshot/kimi-k2"],
      review: ["openai/gpt-5-codex", "anthropic/claude-opus"],
      testing: ["moonshot/kimi-k2", "anthropic/claude-sonnet"],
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
          planning: ["anthropic/claude-opus", "google/gemini-pro", "openai/gpt-5-codex"],
          coding: ["openai/gpt-5-codex", "anthropic/claude-sonnet", "moonshot/kimi-k2", "zhipu/glm-4.6"],
          review: ["anthropic/claude-opus", "google/gemini-pro"],
          testing: ["zhipu/glm-4.6", "moonshot/kimi-k2", "anthropic/claude-sonnet"],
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

const MODEL_ID = /^[a-z0-9][a-z0-9_-]*\/[a-z0-9][a-z0-9._-]*$/;
const PROVIDER_ID = /^[a-z0-9][a-z0-9_-]*$/;

function matchesEntry(model: string, entry: string): boolean {
  return entry === model || entry === providerOf(model);
}

export function eligibleForRole(config: StudioConfig, role: Role, model: string): string | null {
  const r = config.roles[role];
  if (r.deny.some((e) => matchesEntry(model, e))) return i18n.t("config.reason.denied", { role: roleLabel(role) });
  if (r.allow.length > 0 && !r.allow.some((e) => matchesEntry(model, e))) return i18n.t("config.reason.notAllowed", { role: roleLabel(role) });
  return null;
}

export function validateConfig(c: StudioConfig): ConfigIssue[] {
  const issues: ConfigIssue[] = [];
  if (!Number.isInteger(c.autonomy) || c.autonomy < 70 || c.autonomy > 100) {
    issues.push({ path: "autonomy", message: i18n.t("config.issue.autonomy") });
  }
  const f = c.switching.failoverAtPct;
  if (!Number.isInteger(f) || f < 50 || f > 100) {
    issues.push({ path: "switching.failover_at_pct", message: i18n.t("config.issue.threshold") });
  }
  const a = c.review.minApprovals;
  if (!Number.isInteger(a) || a < 0 || a > 3) {
    issues.push({ path: "review.min_approvals", message: i18n.t("config.issue.approvals") });
  }
  for (const kind of TASK_KINDS) {
    const list = c.tasks[kind];
    if (list.length === 0) issues.push({ path: `tasks.${kind}`, message: i18n.t("config.issue.noModel", { task: taskLabel(kind) }) });
    for (const m of list) {
      if (!MODEL_ID.test(m)) issues.push({ path: `tasks.${kind}`, message: i18n.t("config.issue.modelId", { value: i18n.ltr(m) }) });
    }
    if (new Set(list).size !== list.length) issues.push({ path: `tasks.${kind}`, message: i18n.t("config.issue.duplicateModel", { task: taskLabel(kind) }) });
    const role = TASK_ROLE[kind];
    if (list.length > 0 && list.every((m) => eligibleForRole(c, role, m) !== null)) {
      issues.push({ path: `tasks.${kind}`, message: i18n.t("config.issue.noneEligible", { task: taskLabel(kind), role: roleLabel(role) }) });
    }
  }
  for (const role of ROLES) {
    const { allow, deny } = c.roles[role];
    for (const e of [...allow, ...deny]) {
      if (!MODEL_ID.test(e) && !PROVIDER_ID.test(e)) {
        issues.push({ path: `roles.${role}`, message: i18n.t("config.issue.entryId", { value: i18n.ltr(e) }) });
      }
    }
    const both = allow.filter((e) => deny.includes(e));
    if (both.length) issues.push({ path: `roles.${role}`, message: i18n.t("config.issue.bothLists", { role: roleLabel(role), entries: i18n.ltr(both.join(", ")) }) });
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
    let i = 1;
    const body = v.slice(0, -1);
    while (i < body.length) {
      const ch = body[i];
      if (ch === undefined) break;
      if (/[\s,]/.test(ch)) {
        i++;
        continue;
      }
      if (ch !== '"') return undefined;
      const s = parseString(body, i);
      if (!s) return undefined;
      items.push(s.value);
      i = s.end;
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
        errors.push({ path: "", line: lineNo, message: i18n.t("config.toml.header", { text: i18n.ltr(line) }) });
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
          errors.push({ path: path.join("."), line: lineNo, message: i18n.t("config.toml.alreadyValue", { key: i18n.ltr(p) }) });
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
      errors.push({ path: "", line: lineNo, message: i18n.t("config.toml.expected") });
      continue;
    }
    const key = line.slice(0, eq).trim();
    if (!KEY.test(key)) {
      errors.push({ path: "", line: lineNo, message: i18n.t("config.toml.invalidKey", { key: i18n.ltr(key) }) });
      continue;
    }
    const value = parseValue(line.slice(eq + 1));
    if (value === undefined) {
      errors.push({ path: prefix + key, line: lineNo, message: i18n.t("config.toml.invalidValue", { key: i18n.ltr(key) }) });
      continue;
    }
    if (key in table) {
      errors.push({ path: prefix + key, line: lineNo, message: i18n.t("config.toml.duplicateKey", { key: i18n.ltr(key) }) });
      continue;
    }
    table[key] = value;
    lines[prefix + key] = lineNo;
  }
  return { data, lines, errors };
}

function tbl(v: TomlValue | TomlTable | undefined): TomlTable | undefined {
  return typeof v === "object" && v !== null && !Array.isArray(v) ? v : undefined;
}

/** Power Mode → config. Unknown keys and type errors are reported with lines. */
export function fromToml(text: string): { config: StudioConfig | null; issues: ConfigIssue[] } {
  const parsed = parseToml(text);
  const issues = [...parsed.errors];
  const at = (path: string) => parsed.lines[path];
  const base = cloneConfig(DEFAULT_CONFIG);
  const d = parsed.data;

  const want = <T extends TomlValue>(
    path: string,
    v: TomlValue | TomlTable | undefined,
    check: (x: unknown) => x is T,
    what: MessageKey,
  ): T | undefined => {
    if (v === undefined) return undefined;
    if (check(v)) return v;
    const line = at(path);
    const message = i18n.t("config.toml.mustBe", { key: i18n.ltr(path), kind: i18n.t(what) });
    issues.push(line === undefined ? { path, message } : { path, line, message });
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
      issues.push(line === undefined ? { path: k, message: i18n.t("config.toml.unknownKey", { key: i18n.ltr(k) }) } : { path: k, line, message: i18n.t("config.toml.unknownKey", { key: i18n.ltr(k) }) });
    }
  }

  const preset = want("preset", d["preset"], isStr, "config.toml.kind.text");
  if (preset !== undefined) {
    if (preset === "custom" || (PRESET_IDS as readonly string[]).includes(preset)) base.preset = preset as StudioConfig["preset"];
    else issues.push({ path: "preset", line: at("preset") ?? 1, message: i18n.t("config.toml.unknownPreset", { name: i18n.ltr(preset) }) });
  }
  const autonomy = want("autonomy", d["autonomy"], isNum, "config.toml.kind.integer");
  if (autonomy !== undefined) base.autonomy = autonomy;

  const sw = tbl(d["switching"]);
  if (sw) {
    base.switching.autoWithinTier = want("switching.auto_within_tier", sw["auto_within_tier"], isBool, "config.toml.kind.boolean") ?? base.switching.autoWithinTier;
    base.switching.autoReturnOnRecovery =
      want("switching.auto_return_on_recovery", sw["auto_return_on_recovery"], isBool, "config.toml.kind.boolean") ?? base.switching.autoReturnOnRecovery;
    base.switching.failoverAtPct = want("switching.failover_at_pct", sw["failover_at_pct"], isNum, "config.toml.kind.integer") ?? base.switching.failoverAtPct;
  }
  const rv = tbl(d["review"]);
  if (rv) {
    base.review.humanOnBreaking = want("review.human_on_breaking", rv["human_on_breaking"], isBool, "config.toml.kind.boolean") ?? base.review.humanOnBreaking;
    base.review.minApprovals = want("review.min_approvals", rv["min_approvals"], isNum, "config.toml.kind.integer") ?? base.review.minApprovals;
  }
  const tasks = tbl(d["tasks"]);
  if (tasks) {
    for (const k of Object.keys(tasks)) {
      if (!(TASK_KINDS as readonly string[]).includes(k)) {
        issues.push({ path: `tasks.${k}`, line: at(`tasks.${k}`) ?? 1, message: i18n.t("config.toml.unknownTask", { name: i18n.ltr(k) }) });
        continue;
      }
      const list = want(`tasks.${k}`, tasks[k], isList, "config.toml.kind.models");
      if (list) base.tasks[k as TaskKind] = list;
    }
  }
  const roles = tbl(d["roles"]);
  if (roles) {
    for (const r of Object.keys(roles)) {
      const t = tbl(roles[r]);
      if (!(ROLES as readonly string[]).includes(r) || !t) {
        issues.push({ path: `roles.${r}`, line: at(`roles.${r}`) ?? 1, message: i18n.t("config.toml.unknownRole", { name: i18n.ltr(r) }) });
        continue;
      }
      const allow = want(`roles.${r}.allow`, t["allow"], isList, "config.toml.kind.list") ?? [];
      const deny = want(`roles.${r}.deny`, t["deny"], isList, "config.toml.kind.list") ?? [];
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
      steps.push({ model, account: null, outcome: "skipped", reason: i18n.t("config.reason.noAccount"), viaTier });
      continue;
    }
    for (const a of serving) {
      const pct = a.live.pct;
      if (exhausted.has(a.id)) {
        steps.push({ model, account: a.id, outcome: "skipped", reason: i18n.t("config.reason.simulated"), viaTier });
      } else if (a.status === "exhausted" || a.status === "cooldown") {
        steps.push({ model, account: a.id, outcome: "skipped", reason: i18n.t("config.reason.accountState", { state: i18n.t(`switcher.state.${a.status}`) }), viaTier });
      } else if (a.subscriptionCompany && thresholdCompanies.has(a.subscriptionCompany)) {
        steps.push({ model, account: a.id, outcome: "skipped", reason: i18n.t("config.reason.earlierHasQuota"), viaTier });
      } else if (pct !== null && pct >= config.switching.failoverAtPct && !(exhaustedCompany && a.subscriptionCompany === exhaustedCompany)) {
        if (a.subscriptionCompany) thresholdCompanies.add(a.subscriptionCompany);
        steps.push({ model, account: a.id, outcome: "skipped", reason: i18n.t("config.reason.overThreshold", { used: i18n.percent(pct / 100), threshold: i18n.percent(config.switching.failoverAtPct / 100) }), viaTier });
        firstAtThreshold ??= steps.at(-1);
      } else {
        steps.push({ model, account: a.id, outcome: "selected", reason: viaTier ? i18n.t("config.reason.sameGroup") : i18n.t("config.reason.firstChoice"), viaTier });
        return { steps, selected: { model, account: a.id } };
      }
    }
  }
  if (firstAtThreshold?.account) {
    firstAtThreshold.outcome = "selected";
    firstAtThreshold.reason = i18n.t("config.reason.firstAvailable");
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
      switchBack = i18n.t("config.switchBack.sameCompany", { account: selected.account });
      return { steps, selected, primary, switchBack };
    }
    switchBack = !config.switching.autoReturnOnRecovery
      ? i18n.t("config.switchBack.manual", { account: selected.account })
      : acct?.live.resetsAt
        ? i18n.t("config.switchBack.autoAt", { account: primary.account, time: i18n.time(acct.live.resetsAt) })
        : i18n.t("config.switchBack.auto", { account: primary.account });
  }
  return { steps, selected, primary, switchBack };
}

/** Why Tamma moved to another account, as catalog keys (translate with `i18n.t`). */
export const FAILOVER_REASON_LABEL: Record<FailoverReason, MessageKey> = {
  preemptive: "switch.reason.preemptive",
  exhausted: "switch.reason.exhausted",
  recovered: "switch.reason.recovered",
  manual: "switch.reason.manual",
  error: "switch.reason.error",
};
