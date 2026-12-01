import { describe, expect, it, vi } from "vitest";
import {
  ACCOUNT_FOLDER_FALLBACK,
  accountFolderErrorMessage,
  getProviderIdentityDraft,
  normalFolderOwner,
  systemTool,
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

describe("account folder helpers", () => {
  const accounts = [
    { instanceId: "claude", driver: "claudeAgent", displayName: "Claude Code", accountHome: "system" as const, accountFolder: "~/.claude" },
    { instanceId: "codex-work", driver: "codex", displayName: "Work", accountHome: { custom: "/x/codex-work" }, accountFolder: "/x/codex-work" },
    { instanceId: "codex-iso", driver: "codex", displayName: "Iso", accountHome: "isolated" as const },
  ];

  it("finds the account on a tool's normal folder, including registry adapters of the same tool", () => {
    expect(normalFolderOwner(accounts, "claudeAgent")?.instanceId).toBe("claude");
    expect(normalFolderOwner(accounts, "acpRegistry:claude-acp")?.instanceId).toBe("claude");
    expect(normalFolderOwner(accounts, "claudeAgent", "CLAUDE")).toBeNull();
    expect(normalFolderOwner(accounts, "codex")).toBeNull();
    expect(systemTool("acpRegistry:kimi-code")).toBe("kimi-code");
  });

  it("explains folder conflicts in plain English for every tool", () => {
    const err = (id: string) => ({ code: "DAEMON.CONFLICT", message: `Tamma reported an error -32010: Account folder already used by ${id}` });
    expect(accountFolderErrorMessage(err("claude"), "Claude", accounts)).toBe(
      "Your other Claude account (Claude Code) already uses the normal Claude folder (~/.claude). Choose 'Separate account' to sign in fresh, or pick another existing Claude folder.");
    expect(accountFolderErrorMessage(err("codex-work"), "Codex", accounts)).toBe(
      "Your other Codex account (Work) already uses this folder (/x/codex-work). Choose 'Separate account' to sign in fresh, or pick a different folder.");
    expect(accountFolderErrorMessage(err("gone"), "Codex", accounts)).toMatch(/^Another Codex account already uses the normal Codex folder\./);
  });

  it("keeps readable guidance and hides raw codes", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32602: Choose an account folder outside a Git repository" }, "Claude", []))
      .toBe("Choose an account folder outside a Git repository");
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32603: boom" }, "Claude", []))
      .toBe(ACCOUNT_FOLDER_FALLBACK);
    expect(accountFolderErrorMessage({ code: "DAEMON.TIMEOUT", message: "Tamma took too long to respond" }, "Claude", []))
      .toBe("Tamma took too long to respond");
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });
});
