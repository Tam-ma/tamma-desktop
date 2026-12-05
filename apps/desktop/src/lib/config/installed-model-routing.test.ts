import { expect, it } from "vitest";
import { deniedByRules } from "../settings/roles";
import { adaptPreset, modelChoices } from "./settings-routing";
import { presetConfig, TASK_KINDS } from "./studio";

it("offers installed models in stable order for each task when the preset's providers are unavailable", () => {
  const choices = modelChoices({ accounts: [
    { instance_id: "local", driver: "custom-driver", models: ["group/model", 4, "spare", "spare"] },
    { instance_id: "offline", enabled: false, vendor: "disabled", models: ["hidden"] },
    { vendor: "missing-id", models: ["hidden"] },
    { instance_id: "missing-driver", models: ["hidden"] },
  ] });
  const config = adaptPreset(presetConfig("balanced-75"), choices);
  for (const kind of TASK_KINDS) {
    expect(config.tasks[kind]).toEqual(["group/model#local", "custom-driver/spare#local"]);
  }
});

it("preserves preset routing on a machine with no discovered models", () => {
  const choices = modelChoices([{ instance_id: "local", vendor: "local" }]);
  const config = adaptPreset(presetConfig("balanced-75"), choices);
  expect(config.tasks).toEqual(presetConfig("balanced-75").tasks);
});

it("applies an account's saved default-model rule only to the matching installed model", () => {
  const choices = modelChoices(["work", "personal"].map(instance_id => ({
    instance_id, vendor: "example", driver: "tool", models: ["large", "small"], default_model: "large",
  })));
  for (const field of ["allow", "deny"] as const) {
    const rules = { allow: [] as string[], deny: [] as string[] };
    rules[field].push("example/default#WORK#default");
    const allowed = choices.filter(choice => !deniedByRules(rules, choice)).map(choice => choice.key);
    expect(allowed).toEqual(field === "allow" ? ["example/large#work"] : [
      "example/small#work", "example/large#personal", "example/small#personal",
    ]);
    rules[field] = ["other/default#work#default"];
    expect(choices.filter(choice => !deniedByRules(rules, choice))).toHaveLength(field === "allow" ? 0 : choices.length);
  }
});
