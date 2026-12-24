import { describe, expect, it } from "vitest";
import { en } from "../../../i18n/catalog.en";
import {
  deriveAvailableInstanceId,
  deriveModelsForDisplay,
  groupModelsForDisplay,
  moveModelInGroup,
  nextHiddenModelsForBulkToggle,
  resolveSelectedInstanceId,
  sortProviderInstances,
  validateCustomModelSlug,
  validateInstanceId,
} from "./ProvidersSettingsPanel.logic";
import type { ProviderInstance } from "./providerStatus";

function makeInstance(patch: Partial<ProviderInstance> & Pick<ProviderInstance, "instanceId" | "driver">): ProviderInstance {
  return {
    displayName: patch.instanceId,
    account: "",
    plan: "",
    enabled: true,
    accentColor: null,
    binaryPath: null,
    models: [],
    state: "active",
    generation: 1,
    ...patch,
  };
}

describe("ProvidersSettingsPanel.logic", () => {
  it("validates instance IDs including case-insensitive collision checks", () => {
    const existing = new Set(["claude-work"]);
    expect(validateInstanceId("", existing)).toContain("required");
    expect(validateInstanceId("-bad", existing)).toContain("Start with");
    expect(validateInstanceId("has space", existing)).toContain("Start with");
    expect(validateInstanceId("Claude-Work", existing)).toContain("already exists");
    expect(validateInstanceId("claude-personal", existing)).toBeNull();
  });

  it("derives collision-safe IDs for multiple instances of the same driver", () => {
    expect(deriveAvailableInstanceId("claudeAgent", "Claude Code", "Claude Code", new Set())).toBe("claude");
    expect(
      deriveAvailableInstanceId("claudeAgent", "Claude Code", "Claude Code", new Set(["claude"])),
    ).toBe("claude-2");
    expect(
      deriveAvailableInstanceId("claudeAgent", "Work Account", "Claude Code", new Set(["claude"])),
    ).toBe("claude-work-account");
    expect(
      deriveAvailableInstanceId("codex", "Codex Team", "Codex", new Set(["codex-team"])),
    ).toBe("codex-team-2");
  });

  it("sorts provider instances by canonical driver order then display name", () => {
    const sorted = sortProviderInstances([
      makeInstance({ instanceId: "gemini-1", driver: "gemini", displayName: "Gemini" }),
      makeInstance({ instanceId: "claude-b", driver: "claudeAgent", displayName: "Claude Work" }),
      makeInstance({ instanceId: "claude-a", driver: "claudeAgent", displayName: "Claude Personal" }),
      makeInstance({ instanceId: "codex-1", driver: "codex", displayName: "Codex" }),
    ]);
    expect(sorted.map((i) => i.instanceId)).toEqual(["claude-a", "claude-b", "codex-1", "gemini-1"]);
    expect(resolveSelectedInstanceId(sorted, "codex-1")).toBe("codex-1");
    expect(resolveSelectedInstanceId(sorted, "missing")).toBe("claude-a");
    expect(resolveSelectedInstanceId([], null)).toBeNull();
  });

  it("groups, reorders, and bulk-toggles models correctly", () => {
    const models = deriveModelsForDisplay(["m1", "m2", "m3"], ["custom-1", "m2"]);
    expect(models.map((m) => `${m.slug}:${m.isCustom}`)).toEqual([
      "m1:false",
      "m2:false",
      "m3:false",
      "custom-1:true",
    ]);

    const fav = new Set(["m3"]);
    const hid = new Set(["m2"]);
    const grouped = groupModelsForDisplay(models, {
      favoriteModels: fav,
      hiddenModels: hid,
      modelOrder: ["custom-1", "m1"],
    });
    expect(grouped.map((m) => m.slug)).toEqual(["m3", "custom-1", "m1", "m2"]);

    // Cannot move across group boundaries (m3 is favorite, custom-1 is visible).
    expect(moveModelInGroup(grouped, "m3", 1, fav, hid)).toBeNull();
    // Can move within visible group (custom-1 <-> m1).
    expect(moveModelInGroup(grouped, "m1", -1, fav, hid)).toEqual(["m3", "m1", "custom-1", "m2"]);

    // Bulk hide all built-in models, then bulk show all.
    const allHidden = nextHiddenModelsForBulkToggle(models, ["m2"]);
    expect(allHidden).toEqual(["m2", "m1", "m3"]);
    expect(nextHiddenModelsForBulkToggle(models, allHidden)).toEqual([]);
  });

  it("validates custom model slugs", () => {
    expect(validateCustomModelSlug("", ["m1"], [])).toEqual({ ok: false, error: en["providers.model.required"] });
    expect(validateCustomModelSlug("bad slug", ["m1"], [])).toEqual({
      ok: false,
      error: en["providers.model.spaces"],
    });
    expect(validateCustomModelSlug("m1", ["m1"], [])).toEqual({
      ok: false,
      error: en["providers.model.listed"],
    });
    expect(validateCustomModelSlug("c1", ["m1"], ["c1"])).toEqual({
      ok: false,
      error: "That custom model is already saved.",
    });
    expect(validateCustomModelSlug(" claude-opus-4-6 ", ["m1"], [])).toEqual({
      ok: true,
      slug: "claude-opus-4-6",
    });
  });
});
