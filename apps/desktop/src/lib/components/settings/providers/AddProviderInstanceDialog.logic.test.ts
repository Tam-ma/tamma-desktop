import { describe, expect, it, vi } from "vitest";
import {
  ACCOUNT_FOLDER_FALLBACK,
  accountFolderErrorMessage,
  getProviderIdentityDraft,
  normalFolderFor,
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

  it("names the folder and the account using it, with that account's own tool", () => {
    const err = (id: string) => ({ code: "DAEMON.CONFLICT", message: `Tamma reported an error -32010: Account folder already used by ${id}` });
    expect(accountFolderErrorMessage(err("claude"), "Claude", accounts)).toBe(
      "~/.claude is already used by your Claude account 'Claude Code'. Choose 'Separate account' to sign in fresh, or pick a different folder.");
    // A custom Claude folder that collides with a Codex account names Codex, not Claude.
    expect(accountFolderErrorMessage(err("codex-work"), "Claude", accounts)).toBe(
      "/x/codex-work is already used by your Codex account 'Work'. Choose 'Separate account' to sign in fresh, or pick a different folder.");
    expect(accountFolderErrorMessage(err("gone"), "Codex", accounts)).toBe(
      "This folder is already used by another account. Choose 'Separate account' to sign in fresh, or pick a different folder.");
  });

  it("names the backend's Normal sign-in folder, falling back to the account using it", () => {
    const backend = { claudeAgent: { folder: "~/.claude", source: null }, opencode: { folder: "~/data/opencode", source: "XDG_DATA_HOME" } };
    expect(normalFolderFor([], "claudeAgent", backend)).toEqual({ folder: "~/.claude", source: null });
    expect(normalFolderFor([], "acpRegistry:claude-acp", backend)).toEqual({ folder: "~/.claude", source: null });
    expect(normalFolderFor([], "opencode", backend)).toEqual({ folder: "~/data/opencode", source: "XDG_DATA_HOME" });
    expect(normalFolderFor(accounts, "claudeAgent", {})).toEqual({ folder: "~/.claude", source: null });
    expect(normalFolderFor([], "acpRegistry:goose", {})).toBeNull();
    expect(normalFolderOwner(accounts, "claudeAgent", undefined, "api")).toBeNull();
  });

  it("explains a removed account's name in plain English", () => {
    expect(accountFolderErrorMessage({
      code: "DAEMON.CONFLICT",
      message: "Tamma reported an error -32010: provider instance `claude` was removed and its id is retired (tombstone); ids are compared case-insensitively",
    }, "Claude", [])).toBe(
      "An account you removed used this name. For now, give the new account a different name, for example claude-2. Reusing removed names is coming in the next update.");
  });

  it("keeps readable guidance and hides raw codes", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32602: Choose an account folder outside a Git repository" }, "Claude", []))
      .toBe("Choose an account folder outside a Git repository");
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32602: Account folder must not traverse a symbolic link" }, "Claude", []))
      .toBe("Account folder must not traverse a symbolic link");
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32602: XDG_DATA_HOME must contain an absolute folder path" }, "OpenCode", []))
      .toBe("XDG_DATA_HOME must contain an absolute folder path");
    expect(accountFolderErrorMessage({ code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32603: boom" }, "Claude", []))
      .toBe(ACCOUNT_FOLDER_FALLBACK);
    expect(accountFolderErrorMessage({ code: "DAEMON.TIMEOUT", message: "Tamma took too long to respond" }, "Claude", []))
      .toBe("Tamma took too long to respond");
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });
});
