import { describe, expect, it } from "vitest";
import { en, type MessageKey } from "../i18n/catalog.en";
import { format } from "../i18n/i18n.svelte";
import { COST_TIER_LIMITS, costMark, costTier, formatPerMillion } from "./costMark";

const t = (key: MessageKey, params?: Record<string, string | number>) => format(en[key], params ?? {});

describe("cost marks", () => {
  it("tiers by output price per million tokens, at each boundary", () => {
    expect(COST_TIER_LIMITS).toEqual({ low: 5, mid: 20 });
    expect(costTier(0)).toBe(1);
    expect(costTier(0.5)).toBe(1); // Haiku 5.5, gpt-6-luna
    expect(costTier(5)).toBe(1); // gpt-6.1-terra: $5 is still `$`
    expect(costTier(5.01)).toBe(2);
    expect(costTier(10)).toBe(2); // Sonnet 5.5, gpt-6.2-sol
    expect(costTier(20)).toBe(2); // Opus 5.5: $20 is still `$$`
    expect(costTier(20.01)).toBe(3);
    expect(costTier(40)).toBe(3); // Fable 5.2, gpt-6.2-astra
  });

  it("never guesses an unknown price: no mark, and the tooltip says so", () => {
    for (const price of [undefined, null, { input: 4, output: null }, { input: null, output: Number.NaN }]) {
      expect(costTier(price?.output)).toBeNull();
      expect(costMark(price, {}, t)).toEqual({ tier: null, mark: "", tooltip: "price unknown" });
    }
  });

  it("gives the actual numbers in the tooltip", () => {
    expect(costMark({ input: 4, output: 20 }, {}, t)).toEqual({ tier: 2, mark: "$$", tooltip: "$4 in / $20 out per million tokens" });
    expect(costMark({ input: 0.1, output: 0.5 }, {}, t).tooltip).toBe("$0.10 in / $0.50 out per million tokens");
    expect(costMark({ input: null, output: 40 }, {}, t)).toEqual({ tier: 3, mark: "$$$", tooltip: "$40 out per million tokens" });
    expect(formatPerMillion(2.5)).toBe("$2.50");
  });

  it("on a subscription the mark is relative quota use, and the tooltip says so", () => {
    const mark = costMark({ input: 8, output: 40 }, { subscription: true }, t);
    expect(mark.mark).toBe("$$$");
    expect(mark.tooltip).toContain("relative quota use");
    expect(mark.tooltip).toContain("$8 in / $40 out per million tokens");
  });
});
