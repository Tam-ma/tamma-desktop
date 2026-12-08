import { obj, type SettingsEntry } from "../ipc/daemon-ops";
import { TASK_KINDS, type StudioConfig, type TaskKind } from "./studio";

import { getDriverMeta } from "../components/settings/providers/providerDriverMeta";
import type { ModelPrice } from "../usage/costMark";

export const ROUTING_ROLE: Record<TaskKind, string> = {
  research: "researcher",
  clarity: "analyst",
  planning: "planner",
  testing: "tester",
  coding: "implementer",
  review: "reviewer",
  debug: "debugger",
  chat: "orchestrator",
  docs: "tech-writer",
};

export interface ModelChoice extends SettingsEntry {
  key: string;
  vendor: string;
  accountLabel?: string;
  legacyKey?: string;
  defaultModel?: string;
  provider?: string;
  billing?: string;
  /** API list price of this model (the account's default model for `model: ""`), when Tamma knows it. */
  price?: ModelPrice;
}

/** A `model_prices` value from the account view. */
function priceOf(raw: unknown): ModelPrice | undefined {
  const p = obj(raw);
  const n = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : null);
  return n(p["output"]) === null && n(p["input"]) === null ? undefined : { input: n(p["input"]), output: n(p["output"]) };
}

export function modelChoices(raw: unknown): ModelChoice[] {
  const rows = Array.isArray(raw) ? raw : obj(raw)["accounts"];
  if (!Array.isArray(rows)) throw new Error("Could not read the available providers.");
  return rows.flatMap((row) => {
    const a = obj(row);
    const id = a["instance_id"];
    const vendor = a["vendor"] ?? a["driver"];
    if (typeof id !== "string" || typeof vendor !== "string" || a["enabled"] === false) return [];
    const models = Array.isArray(a["models"]) ? a["models"].filter((m): m is string => typeof m === "string") : [];
    if (a["billing"] === "subscription") models.push("");
    const tool = getDriverMeta(String(a["driver"]))?.shortLabel ?? vendor;
    const accountLabel = `${tool} (${a["account"] || a["display_name"] || id})`;
    const provider = String(a["provider"] ?? (a["driver"] === "claudeAgent" ? "claude" : a["driver"] ?? vendor));
    const defaultModel = typeof a["default_model"] === "string" ? a["default_model"] : "";
    const billing = typeof a["billing"] === "string" ? a["billing"] : undefined;
    const prices = obj(a["model_prices"]);
    return models.map(model => {
      const legacyKey = model.includes("/") ? model : `${vendor}/${model || "default"}`;
      const key = `${legacyKey}#${id}${model ? "" : "#default"}`;
      const price = priceOf(prices[model || defaultModel]);
      return {key, legacyKey, vendor, instance_id: id, model, accountLabel, defaultModel, provider, ...(billing ? { billing } : {}), ...(price ? { price } : {})};
    });
  });
}

// Adapt preset preferences to the models installed on this machine. A custom
// priority always names an exact model and never silently substitutes another.
export function adaptPreset(config: StudioConfig, choices: ModelChoice[]): StudioConfig {
  if (!choices.length) return config;
  for (const kind of TASK_KINDS) {
    const keys = [...new Set(config.tasks[kind].flatMap(key => {
      const choice = choices.find(c => c.key === key || c.legacyKey === key) ?? choices.find(c => c.vendor === key.split("/")[0]);
      return choice ? [choice.key] : [];
    }))];
    config.tasks[kind] = keys.length ? keys : [...new Set(choices.map(c => c.key))];
  }
  return config;
}

/**
 * `next` with `current`'s rankings and role rules. Which accounts and models do each kind
 * of work is chosen on AI accounts → Roles alone; a preset never changes it.
 */
export function keepRankings(next: StudioConfig, current: StudioConfig): StudioConfig {
  const copy = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;
  return { ...next, tasks: copy(current.tasks), roles: copy(current.roles) };
}

