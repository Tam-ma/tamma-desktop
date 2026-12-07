import { expect, it } from "vitest";
import { modelChoices } from "./settings-routing";
import { fromToml, presetConfig, toToml, validateConfig } from "./studio";

it("returns actionable line numbers for invalid account priorities, review settings and role rules", () => {
  const config = presetConfig("balanced-75");
  config.tasks.planning = [];
  config.tasks.docs = ["invalid id"];
  config.tasks.review = ["example/one", "example/one"];
  config.review.minApprovals = 4;
  config.roles.coder = { allow: ["bad rule", "example"], deny: ["example"] };
  const text = toToml(config);
  const result = fromToml(text);
  expect(result.config).toBeNull();
  for (const [path, term] of [
    ["tasks.planning", "at least one model"], ["tasks.docs", "not a provider/model id"],
    ["tasks.review", "lists a model twice"], ["review.min_approvals", "min approvals"],
    ["roles.coder", "not a provider or model id"], ["roles.coder", "both allows and denies"],
  ] as const) {
    const issue = result.issues.find(i => i.path === path && i.message.includes(term));
    expect(issue?.line, JSON.stringify({ path, diagnostics: result.issues })).toBeGreaterThan(0);
    expect(text.split("\n")[issue!.line! - 1]).toBeTruthy();
  }
});

it("refuses an unresolved account default when a restricted role needs to know the model", () => {
  const config = presetConfig("balanced-75");
  const choices = modelChoices([{ instance_id: "docs", vendor: "example", billing: "subscription" }]);
  const key = choices[0]!.key;
  config.tasks.coding = [key];
  config.roles.coder.deny = ["example/large"];
  expect(validateConfig(config)).not.toContainEqual(expect.objectContaining({ path: "tasks.coding" }));
  expect(validateConfig(config, choices)).toContainEqual({ path: "tasks.coding", message: "no coding model is eligible for the coder role" });
  config.roles.coder.deny = ["other"];
  expect(validateConfig(config, choices)).not.toContainEqual(expect.objectContaining({ path: "tasks.coding" }));
});

it("honors a provider-qualified model from a router account when validating role eligibility", () => {
  const config = presetConfig("balanced-75");
  const choices = modelChoices([{ instance_id: "work", vendor: "router", models: ["example/model"] }]);
  config.tasks.docs = [choices[0]!.key];
  config.roles.writer.allow = ["example/model#work"];
  expect(validateConfig(config, choices)).not.toContainEqual(expect.objectContaining({ path: "tasks.docs" }));
  config.roles.writer.deny = ["example/model#work"];
  expect(validateConfig(config, choices)).toContainEqual({ path: "tasks.docs", message: "no docs model is eligible for the writer role" });
});
