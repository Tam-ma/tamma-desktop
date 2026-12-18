import { describe, expect, it } from "vitest";
import {
  ALWAYS_ASK_LEVEL,
  FULL_AUTO_LEVEL,
  RESOLVE_AMBIGUITY_ACTION_ID,
  actionLevelChoices,
  effectiveActionLevel,
  minAllowedLevel,
  parseActionOverrides,
} from "./action-overrides";

describe("action-overrides", () => {
  it("offers only Always ask (101) and Full Auto (100) for orc.resolve.ambiguity", () => {
    const choices = actionLevelChoices({ shippedLevel: ALWAYS_ASK_LEVEL, minLevel: FULL_AUTO_LEVEL, locked: false });
    expect(choices.map((c) => c.value)).toEqual([101, 100]);
    expect(choices.every((c) => c.value >= 100)).toBe(true);
  });

  it("offers only Always ask (101) for locked actions", () => {
    const choices = actionLevelChoices({ shippedLevel: ALWAYS_ASK_LEVEL, minLevel: null, locked: true });
    expect(choices.map((c) => c.value)).toEqual([101]);
    expect(minAllowedLevel({ minLevel: 10, locked: true })).toBe(101);
  });

  it("clamps a stored value below min_level up to 100", () => {
    const spec = { shippedLevel: ALWAYS_ASK_LEVEL, minLevel: FULL_AUTO_LEVEL, locked: false };
    expect(effectiveActionLevel(50, spec)).toBe(100);
    expect(effectiveActionLevel(99, spec)).toBe(100);
    expect(effectiveActionLevel(100, spec)).toBe(100);
    expect(effectiveActionLevel(101, spec)).toBe(101);
    expect(effectiveActionLevel(null, spec)).toBe(101);
  });

  it("clamps raw daemon action_overrides entries to their min_level when parsed", () => {
    const parsed = parseActionOverrides({
      [RESOLVE_AMBIGUITY_ACTION_ID]: { level: 50, shipped_level: 101, min_level: 100 },
    });
    expect(parsed[RESOLVE_AMBIGUITY_ACTION_ID]).toEqual({
      level: 100,
      shippedLevel: 101,
      minLevel: 100,
    });
  });
});
