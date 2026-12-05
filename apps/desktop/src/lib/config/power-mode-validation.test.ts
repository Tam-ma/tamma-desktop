import { describe, expect, it } from "vitest";
import { fromToml, parseToml, presetConfig, resetSection, toToml, type ConfigSection, type StudioConfig } from "./studio";
import { diagnosticsByLine, normalizeResolved, normalizeSimulation } from "./layers";

describe("Power mode validation", () => {
  it.each([
    ["[a..b]", "", "invalid table header"],
    ["value = 1\n[value.child]", "value.child", "already a value"],
    ["[roles.coder]\nallow missing", "", "expected key = value"],
    ['[roles.coder]\nbad key = "one"', "", "invalid key"],
    ['[roles.coder]\nallow = [42]', "roles.coder.allow", "invalid value"],
    ['[roles.coder]\nallow = ["unclosed]', "roles.coder.allow", "invalid value"],
    ['preset = "custom" extra', "preset", "invalid value"],
    ['preset = "custom"\npreset = "full-auto"', "preset", "duplicate key"],
    ['preset = "other"', "preset", "unknown preset"],
    ['[tasks]\nother = ["m"]', "tasks.other", "unknown task kind"],
    ['[roles.other]\nallow = []', "roles.other", "unknown role"],
    ['[roles]\ncoder = false', "roles.coder", "unknown role"],
    ['[switching]\nauto_within_tier = 1', "switching.auto_within_tier", "must be true or false"],
    ['[review]\nmin_approvals = true', "review.min_approvals", "must be an integer"],
    ['[tasks]\ncoding = "m"', "tasks.coding", "must be an array"],
    ['[roles.coder]\ndeny = 3', "roles.coder.deny", "must be an array"],
    ['another = true', "another", "unknown key"],
  ])("rejects %s and identifies the setting to fix", (text, path, message) => {
    const parsed = fromToml(text);
    expect(parsed.config).toBeNull();
    const line = message === "unknown role" && text.startsWith("[roles.other]") ? 1 : text.split("\n").length;
    expect(parsed.issues).toContainEqual(expect.objectContaining({ path, line, message: expect.stringContaining(message) }));
  });

  it("retains escapes and comment markers inside multiline model lists", () => {
    const input = '[roles.coder]\nallow = [\n "a#1", # comment\n "a\\t2", "a\\n3", "a\\"4", "a\\\\5"\n]';
    expect(parseToml(input)).toMatchObject({
      data: { roles: { coder: { allow: ["a#1", "a\t2", "a\n3", 'a"4', "a\\5"] } } },
      lines: { "roles.coder.allow": 2 }, errors: [],
    });
  });

  // BUG: Power mode accepts adjacent array elements without the TOML comma separator.
  it.fails("reports a missing separator at the model chain before it can be saved", () => {
    const source = '[roles.coder]\nallow = ["anthropic" "openai"]';
    expect(fromToml(source)).toMatchObject({ config: null, issues: [expect.objectContaining({ line: 2, path: "roles.coder.allow" })] });
  });

  // BUG: assigning a scalar to a recognized table silently selects the defaults.
  it.fails.each(["review", "roles", "switching", "tasks"])("rejects a scalar %s table", name => {
    expect(fromToml(name + " = false")).toMatchObject({ config: null, issues: [expect.objectContaining({ path: name, line: 1 })] });
  });

  it("groups all diagnostics on a source line and keeps unlocated messages out of the gutter", () => {
    const resolved = normalizeResolved({
      layers: ["unknown", "builtin", "runtime"], diagnostics: [
        { severity: "warning", message: "Review", line: 3, layer: "local" },
        { severity: "info", message: "Imported", line: 3, layer: "runtime" },
        { severity: "unknown", message: "Unlocated", layer: "other" },
      ],
    });
    expect(resolved.layers).toEqual(["builtin", "runtime"]);
    const byLine = diagnosticsByLine(resolved.diagnostics);
    expect([...byLine.keys()]).toEqual([3]);
    expect(byLine.get(3)?.map(d => [d.severity, d.layer, d.message])).toEqual([
      ["warning", "local", "Review"], ["info", "runtime", "Imported"],
    ]);
    expect(resolved.diagnostics[2]).toMatchObject({ severity: "error", layer: null, line: null });
  });

  it("retains the quota reason, fallback account and chosen model in the routing simulation", () => {
    const result = normalizeSimulation({ status: "switched", selected: { instance_id: "second", model: "b" },
      fallback: { instance_id: "second", model: "b", instead_of: "first" }, decisions: [
        { instance_id: "first", model: "b", exclusions: ["offline", { kind: "cost" }, {}, { reason: "quota_exhausted", resets_at_ms: 90 }] },
        { instance_id: "second", model: "a", eligible: true }, { instance_id: "second", model: "b", eligible: true },
      ] });
    expect(result.steps.map(s => s.chosen)).toEqual([false, false, true]);
    expect(result.steps[0]).toMatchObject({ exhausted: true, exhaustedUntil: 90, reasons: ["offline", "cost", "excluded", "quota_exhausted"] });
    expect(result.fallback).toEqual({ account: "second", model: "b", insteadOf: "first" });
    expect(normalizeSimulation({ suspension: {} })).toMatchObject({ selected: null, fallback: null, suspension: "suspended" });
  });
});

const resetKeys = {
  general: "autonomy", switching: "switching", review: "review", tasks: "tasks", roles: "roles",
} as const satisfies Record<ConfigSection, keyof StudioConfig>;

it.each(Object.entries(resetKeys))("round-trips a reset of only the %s section through Power mode", (section, key) => {
  const config = presetConfig("strict-review");
  config.preset = "custom";
  config.autonomy = 10;
  config.tasks.coding = ["openai/alternate"];
  const defaults = presetConfig("balanced-75");
  const updated = resetSection(config, section as ConfigSection);
  const restored = fromToml(toToml(updated));
  expect(restored.issues).toEqual([]);
  expect(restored.config).toEqual({ ...config, [key]: defaults[key] });
  expect(config.autonomy).toBe(10);
  expect(config.tasks.coding).toEqual(["openai/alternate"]);
});
