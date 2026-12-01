import { describe, expect, it } from "vitest";
import { modelChoices } from "./settings-routing";
import { eligibleForRole, presetConfig } from "./studio";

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
