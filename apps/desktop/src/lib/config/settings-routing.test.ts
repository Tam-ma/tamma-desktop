import { describe, expect, it } from "vitest";
import { modelChoices, settingsOrders } from "./settings-routing";
import { presetConfig, TASK_KINDS } from "./studio";

describe("account defaults in role policies", () => {
  const choices = modelChoices([{instance_id: "work", driver: "claudeAgent", vendor: "anthropic",
    billing: "subscription", models: ["opus", "haiku"], default_model: "opus"}]);
  const defaultChoice = choices.find(c => !c.model)!;

  it("rejects a denied default and permits it when the concrete model is allowed", () => {
    const config = presetConfig("balanced-75");
    for (const task of TASK_KINDS) config.tasks[task] = [defaultChoice.key];
    config.roles.reviewer = {allow: [], deny: ["claude/opus"]};
    expect(() => settingsOrders(config, choices)).toThrow(/review/);
    config.roles.reviewer = {allow: ["anthropic/haiku#work"], deny: []};
    expect(() => settingsOrders(config, choices)).toThrow(/review/);
    config.roles.reviewer.allow = ["anthropic/opus#work"];
    const review = settingsOrders(config, choices).find(order => order.role === "reviewer");
    expect(review).toMatchObject({entries: [{instance_id: "work", model: ""}], role_models: config.roles.reviewer});
  });
});
