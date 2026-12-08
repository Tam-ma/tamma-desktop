import { describe, expect, it } from "vitest";
import { keepRankings, modelChoices } from "./settings-routing";
import { eligibleForRole, PRESET_IDS, presetConfig } from "./studio";

describe("account defaults in role policies", () => {
  const choices = modelChoices([{instance_id: "work", driver: "claudeAgent", vendor: "anthropic",
    billing: "subscription", models: ["opus", "haiku"], default_model: "opus"}]);
  const defaultChoice = choices.find(c => !c.model)!;

  it("rejects a denied default and permits it when the concrete model is allowed", () => {
    const config = presetConfig("balanced-75");
    config.roles.reviewer = {allow: [], deny: ["claude/opus"]};
    expect(eligibleForRole(config, "reviewer", defaultChoice.key, defaultChoice)).toBeTruthy();
    config.roles.reviewer = {allow: ["anthropic/haiku#work"], deny: []};
    expect(eligibleForRole(config, "reviewer", defaultChoice.key, defaultChoice)).toBeTruthy();
    config.roles.reviewer.allow = ["anthropic/opus#work"];
    expect(eligibleForRole(config, "reviewer", defaultChoice.key, defaultChoice)).toBeFalsy();
  });
});

describe("presets never change rankings (only AI accounts → Roles does)", () => {
  it("keeps the current task order and role rules and takes everything else from the preset", () => {
    const current = presetConfig(PRESET_IDS[0]!);
    current.tasks.coding = ["custom/model-a", "custom/model-b"];
    current.roles.coder.deny = ["custom/model-c"];
    for (const id of PRESET_IDS) {
      const preset = presetConfig(id);
      const next = keepRankings(preset, current);
      expect(next.tasks).toEqual(current.tasks);
      expect(next.roles).toEqual(current.roles);
      expect(next.tasks).not.toBe(current.tasks);
      expect({ ...next, tasks: preset.tasks, roles: preset.roles }).toEqual(preset);
    }
  });
});
