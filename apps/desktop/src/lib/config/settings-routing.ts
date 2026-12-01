import { obj, type SettingsEntry, type SettingsOrder } from "../ipc/daemon-ops";
import { eligibleForRole, TASK_KINDS, TASK_ROLE, type StudioConfig, type TaskKind } from "./studio";

import { getDriverMeta } from "../components/settings/providers/providerDriverMeta";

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

export interface ModelChoice extends SettingsEntry { key: string; vendor: string; accountLabel?: string; legacyKey?: string }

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
    return models.map(model => {
      const legacyKey = model.includes("/") ? model : `${vendor}/${model || "default"}`;
      const key = `${legacyKey}#${id}${model ? "" : "#default"}`;
      return {key, legacyKey, vendor, instance_id: id, model, accountLabel};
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

export function settingsOrders(config: StudioConfig, choices: ModelChoice[]): SettingsOrder[] {
  const roles = TASK_KINDS.map(kind => ({kind, role:ROUTING_ROLE[kind], policy:TASK_ROLE[kind]}));
  roles.push(
    {kind:"planning", role:"architect", policy:"architect"},
    {kind:"clarity", role:"triager", policy:"analyst"},
  );
  return roles.map(({kind, role, policy}) => {
    const entries = config.tasks[kind].flatMap(key => {
      if (eligibleForRole(config, policy, key)) return [];
      const matching = choices.filter(c => c.key === key || c.legacyKey === key);
      if (!matching.length) throw new Error(`${kind}: ${key} is unavailable.`);
      return matching.map(({instance_id, model}) => ({instance_id, model}));
    });
    if (!entries.length) throw new Error(`${kind}: choose a model allowed for this role.`);
    return {role, entries};
  });
}
