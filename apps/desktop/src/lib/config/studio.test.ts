import { describe, expect, it } from "vitest";
import { proposeConfig, resolveModels } from "../../test/fixtures/assist";
import { DEFAULT_CONFIG, cloneConfig, diffConfig, fromToml, presetConfig, PRESET_IDS, resetSection, toToml, validateConfig } from "./studio";

describe("presets", () => {
  it("every preset is valid and round-trips through TOML", () => {
    for (const id of PRESET_IDS) {
      const c = presetConfig(id);
      expect(validateConfig(c)).toEqual([]);
      const back = fromToml(toToml(c));
      expect(back.issues).toEqual([]);
      expect(back.config).toEqual(c);
    }
  });

  it("Full Auto runs at dial 100; Balanced at 75", () => {
    expect(presetConfig("full-auto").autonomy).toBe(100);
    expect(presetConfig("balanced-75").autonomy).toBe(75);
  });
});

describe("Power TOML", () => {
  it("reports issues with line numbers", () => {
    const text = toToml(DEFAULT_CONFIG).replace(/autonomy = \d+/, "autonomy = 101");
    const { config, issues } = fromToml(text);
    expect(config).toBeNull();
    expect(issues[0]?.line).toBe(text.split("\n").findIndex((l) => l.startsWith("autonomy")) + 1);
  });

  it("accepts autonomy 0 and rejects -1", () => {
    const zero = fromToml(toToml(DEFAULT_CONFIG).replace(/autonomy = \d+/, "autonomy = 0"));
    expect(zero.issues).toEqual([]);
    expect(zero.config?.autonomy).toBe(0);
    const neg = fromToml(toToml(DEFAULT_CONFIG).replace(/autonomy = \d+/, "autonomy = -1"));
    expect(neg.config).toBeNull();
    expect(neg.issues.length).toBeGreaterThan(0);
  });

  it("rejects syntax errors without throwing", () => {
    const { config, issues } = fromToml("[general\nautonomy = ");
    expect(config).toBeNull();
    expect(issues.length).toBeGreaterThan(0);
  });
});

describe("edit helpers", () => {
  it("diffs and resets a single section", () => {
    const c = cloneConfig(DEFAULT_CONFIG);
    c.switching.failoverAtPct = 60;
    c.autonomy = 90;
    expect(diffConfig(DEFAULT_CONFIG, c).map((d) => d.path).sort()).toEqual(["autonomy", "switching.failover_at_pct"].sort());
    const r = resetSection(c, "switching");
    expect(r.switching).toEqual(DEFAULT_CONFIG.switching);
    expect(r.autonomy).toBe(90);
  });
});

describe("Ask orc to configure", () => {
  it("resolves model names from natural language", () => {
    expect(resolveModels("astra 6.2")).toEqual(["astra/astra-6.2"]);
    expect(resolveModels("glm")).toEqual(["zhipu/glm-4.6"]);
  });

  it("understands substitutions and role denials, producing a diff preview", () => {
    const base = cloneConfig(DEFAULT_CONFIG);
    const r = proposeConfig(base, "use astra 6.2 instead of sol and never assign coding to glm");
    for (const list of Object.values(r.config.tasks)) expect(list).not.toContain("sol/sol-1");
    expect(r.config.tasks.coding).not.toContain("zhipu/glm-4.6");
    expect(r.changes.length).toBeGreaterThan(0);
    expect(r.notUnderstood).toEqual([]);
    expect(validateConfig(r.config)).toEqual([]);
  });

  it("is honest about clauses it cannot parse", () => {
    const r = proposeConfig(DEFAULT_CONFIG, "make it go brrr");
    expect(r.changes).toEqual([]);
    expect(r.notUnderstood).toEqual(["make it go brrr"]);
  });
});
