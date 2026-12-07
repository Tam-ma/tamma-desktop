import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import type { DecisionOption, LawhDecision } from "../ipc/types";
import { optionLabel } from "./decided";

const option = (id: string, label: string): DecisionOption => ({ id, label, votes: 0, recommended: false });
const card = { taskKind: "asked_drop" } as LawhDecision;

afterEach(() => {
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

describe("the card that asks the person to drop part of their request", () => {
  it("names its choices Keep it and Drop it, in the person's language", () => {
    i18n.setLocale("en");
    expect(optionLabel(card, option("accept", "Accept"))).toBe("Keep it");
    expect(optionLabel(card, option("reject", "Reject"))).toBe("Drop it");
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    expect(optionLabel(card, option("accept", "Accept"))).toBe("أبقِه");
    expect(optionLabel(card, option("reject", "Reject"))).toBe("احذفه");
  });

  it("leaves other cards' choices as they are", () => {
    expect(optionLabel({ taskKind: "action" } as LawhDecision, option("reject", "Reject"))).toBe("Reject");
  });
});
