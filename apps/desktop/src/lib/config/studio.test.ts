import { describe, expect, it } from "vitest";
import type { ModelTier, ProviderAccount } from "../ipc/types";
import { proposeConfig, resolveModels } from "../../test/fixtures/assist";
import { DEFAULT_CONFIG, cloneConfig, diffConfig, fromToml, presetConfig, PRESET_IDS, resetSection, simulateRouting, toToml, validateConfig } from "./studio";

const acct = (id: string, models: string[], extra: Partial<ProviderAccount> = {}): ProviderAccount => ({
  id,
  provider: id,
  account: "",
  plan: "",
  status: "standby",
  live: { pct: 10, resetsAt: null, observedAt: null },
  passive: { pct: null, resetsAt: null, observedAt: null },
  planCap: null,
  models,
  ...extra,
});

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

describe("simulateRouting", () => {
  const tiers: ModelTier[] = [];
  it("fails over when the primary account is exhausted and reports the switch-back", () => {
    const c = cloneConfig(DEFAULT_CONFIG);
    c.switching.autoReturnOnRecovery = true;
    const first = c.tasks.coding[0]!;
    const second = c.tasks.coding.find((m, i) => i > 0)!;
    const accounts = [acct("a1", [first], { status: "active" }), acct("a2", [second])];
    const base = simulateRouting(c, accounts, tiers, { task: "coding", exhausted: [] });
    expect(base.selected).toEqual({ model: first, account: "a1" });
    const out = simulateRouting(c, accounts, tiers, { task: "coding", exhausted: ["a1"] });
    expect(out.selected?.account).toBe("a2");
    expect(out.steps[0]).toMatchObject({ outcome: "skipped", reason: "simulated at 100% quota" });
    expect(out.switchBack).toMatch(/PROVIDER\.QUOTA\.RECOVERED/);
  });

  it("keeps same-company subscriptions in order until the selected account reaches its limit", () => {
    const model = DEFAULT_CONFIG.tasks.coding[0]!;
    const accounts = [95, 98, 5].map((pct, i) => acct(String(i), [model], {
      subscriptionCompany: "anthropic", live: { pct, resetsAt: null, observedAt: null },
    }));
    const result = simulateRouting(DEFAULT_CONFIG, accounts, tiers, { task: "coding", exhausted: ["0"] });
    expect(result.primary?.account).toBe("0");
    expect(result.selected?.account).toBe("1");
    expect(result.switchBack).toContain("Stays on 1");
  });

  it("returns no selection when nothing is eligible", () => {
    const out = simulateRouting(DEFAULT_CONFIG, [], tiers, { task: "coding", exhausted: [] });
    expect(out.selected).toBeNull();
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
