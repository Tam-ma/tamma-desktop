import { describe, expect, it } from "vitest";
import {
  getProviderIdentityDraft,
  resolveWizardNavigation,
  updateProviderIdentityDraft,
} from "./AddProviderInstanceDialog.logic";

describe("AddProviderInstanceDialog.logic", () => {
  it("isolates identity drafts per driver", () => {
    let drafts = updateProviderIdentityDraft({}, "claudeAgent", "Claude Code", {
      label: "Claude Work",
      accentColor: "#d97757",
      binaryPath: "/opt/homebrew/bin/claude",
    });
    drafts = updateProviderIdentityDraft(drafts, "codex", "Codex", {
      label: "Codex Personal",
    });

    expect(getProviderIdentityDraft(drafts, "claudeAgent", "Claude Code")).toEqual({
      label: "Claude Work",
      accentColor: "#d97757",
      instanceIdOverride: null,
      binaryPath: "/opt/homebrew/bin/claude",
    });
    expect(getProviderIdentityDraft(drafts, "codex", "Codex").label).toBe("Codex Personal");
    expect(getProviderIdentityDraft(drafts, "gemini", "Gemini CLI").label).toBe("Gemini CLI");
  });

  it("blocks advancing past Setup & Identity when instance ID is invalid", () => {
    expect(
      resolveWizardNavigation(1, 2, {
        instanceIdError: "Instance ID is required.",
        createdInstanceId: null,
      }),
    ).toEqual({
      kind: "blocked",
      step: 1,
      error: "Instance ID is required.",
    });

    // Going back to Provider step is still allowed even when ID is invalid.
    expect(
      resolveWizardNavigation(1, 0, {
        instanceIdError: "Instance ID is required.",
        createdInstanceId: null,
      }),
    ).toEqual({
      kind: "navigate",
      step: 0,
    });
  });

  it("keeps the wizard on Sign in once the instance has been created", () => {
    expect(
      resolveWizardNavigation(2, 0, {
        instanceIdError: null,
        createdInstanceId: "claude-work",
      }),
    ).toEqual({
      kind: "navigate",
      step: 2,
    });
  });
});
