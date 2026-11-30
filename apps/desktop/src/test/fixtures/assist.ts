/**
 * Conversational config ("Ask orc to configure", D9-4 AC5) for the demo daemon.
 * Live, the request is submitted to tammad as `CONFIG.ASSIST.REQUESTED` and the
 * proposal arrives as `CONFIG.PROPOSAL.PUBLISHED`; here a small deterministic
 * clause parser stands in so the diff-preview → 1-click Apply flow is real.
 */
import {
  MODEL_CATALOG,
  PRESET_IDS,
  PRESET_META,
  TASK_KINDS,
  TASK_ROLE,
  cloneConfig,
  diffConfig,
  presetConfig,
  providerOf,
  type ConfigChange,
  type StudioConfig,
  type TaskKind,
} from "../../lib/config/studio";

export interface AssistResult {
  config: StudioConfig;
  changes: ConfigChange[];
  understood: string[];
  notUnderstood: string[];
}

const norm = (s: string) => s.toLowerCase().replace(/[^a-z0-9.]+/g, "");

/** Resolve "astra 6.2" / "sonnet" / "glm" to catalogue model ids. */
export function resolveModels(token: string): string[] {
  const t = norm(token);
  if (!t) return [];
  const exact = MODEL_CATALOG.filter((m) => norm(m.id) === t || norm(m.label) === t);
  if (exact.length) return exact.map((m) => m.id);
  return MODEL_CATALOG.filter((m) => norm(m.id).includes(t) || norm(m.label).includes(t)).map((m) => m.id);
}

function taskOf(word: string): TaskKind | null {
  const w = word.toLowerCase();
  const alias: Record<string, TaskKind> = {
    code: "coding",
    implement: "coding",
    tests: "testing",
    test: "testing",
    plan: "planning",
    reviews: "review",
    documentation: "docs",
    doc: "docs",
    ambiguity: "clarity",
    clarify: "clarity",
    debugging: "debug",
  };
  if ((TASK_KINDS as readonly string[]).includes(w)) return w as TaskKind;
  return alias[w] ?? null;
}

function applyClause(c: StudioConfig, clause: string): boolean {
  const s = clause.trim();
  let m = /^(?:use|switch to)\s+(.+?)\s+instead of\s+(.+)$/i.exec(s);
  if (m) {
    const to = resolveModels(m[1] ?? "")[0];
    const from = resolveModels(m[2] ?? "");
    if (!to || from.length === 0) return false;
    for (const k of TASK_KINDS) {
      const list = c.tasks[k].map((x) => (from.includes(x) ? to : x));
      c.tasks[k] = [...new Set(list)];
    }
    return true;
  }
  m = /^never\s+(?:assign|use|give)\s+(\w+)\s+(?:to|for|on)\s+(.+)$/i.exec(s);
  if (m) {
    const kind = taskOf(m[1] ?? "");
    const models = resolveModels(m[2] ?? "");
    if (!kind || models.length === 0) return false;
    const role = TASK_ROLE[kind];
    const providers = [...new Set(models.map(providerOf))];
    c.tasks[kind] = c.tasks[kind].filter((x) => !providers.includes(providerOf(x)));
    const deny = new Set([...c.roles[role].deny, ...providers]);
    c.roles[role] = { allow: c.roles[role].allow.filter((e) => !providers.includes(e)), deny: [...deny] };
    return true;
  }
  m = /^(?:prefer|prioriti[sz]e)\s+(.+?)\s+for\s+(\w+)$/i.exec(s);
  if (m) {
    const model = resolveModels(m[1] ?? "")[0];
    const kind = taskOf(m[2] ?? "");
    if (!model || !kind) return false;
    c.tasks[kind] = [model, ...c.tasks[kind].filter((x) => x !== model)];
    return true;
  }
  m = /^(?:set\s+)?(?:the\s+)?(?:autonomy|dial)(?:\s+dial)?\s+(?:to\s+)?(\d{2,3})$/i.exec(s);
  if (m) {
    c.autonomy = Number(m[1]);
    return true;
  }
  m = /^(?:fail\s*over|failover)\s+at\s+(\d{2,3})\s*%?$/i.exec(s);
  if (m) {
    c.switching.failoverAtPct = Number(m[1]);
    return true;
  }
  if (/don'?t\s+switch\s+back|no\s+auto\s+switch.?back/i.test(s)) {
    c.switching.autoReturnOnRecovery = false;
    return true;
  }
  return false;
}

export function proposeConfig(current: StudioConfig, prompt: string): AssistResult {
  // A preset name anywhere in the prompt starts from that preset.
  let base = cloneConfig(current);
  for (const id of PRESET_IDS) {
    if (norm(prompt).includes(norm(PRESET_META[id].label))) base = presetConfig(id);
  }
  const clauses = prompt
    .split(/\s*(?:,|;|\band\b|\bthen\b|\.\s)\s*/i)
    .map((x) => x.replace(/[.!]$/, "").trim())
    .filter(Boolean);
  const understood: string[] = [];
  const notUnderstood: string[] = [];
  for (const clause of clauses) {
    if (PRESET_IDS.some((id) => norm(clause).includes(norm(PRESET_META[id].label)))) {
      understood.push(clause);
      continue;
    }
    (applyClause(base, clause) ? understood : notUnderstood).push(clause);
  }
  const changed = diffConfig(current, base).length > 0;
  if (changed && base.preset !== "custom" && diffConfig(presetConfig(base.preset as Exclude<StudioConfig["preset"], "custom">), base).length > 0) {
    base.preset = "custom";
  }
  return { config: base, changes: diffConfig(current, base), understood, notUnderstood };
}
