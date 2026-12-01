import { beforeEach, describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({ isTauri: vi.fn(() => true), invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => tauri);

import { loadInheritedFolders, markInheritedFolderSeen } from "./inheritedFolders";

describe("inheritedFolders", () => {
  beforeEach(() => {
    localStorage.clear();
    tauri.isTauri.mockReturnValue(true);
    tauri.invoke.mockReset();
  });

  it("maps the shell's payload and drops malformed rows", async () => {
    tauri.invoke.mockResolvedValue([
      { variable: "CLAUDE_CONFIG_DIR", folder: "~/.claude_other", default_folder: "~/.claude" },
      { variable: "GOOSE_PATH_ROOT", folder: "/srv/goose", default_folder: null },
      { variable: 7, folder: "~/x" },
      null,
    ]);
    expect(await loadInheritedFolders()).toEqual([
      { variable: "CLAUDE_CONFIG_DIR", folder: "~/.claude_other", defaultFolder: "~/.claude" },
      { variable: "GOOSE_PATH_ROOT", folder: "/srv/goose", defaultFolder: null },
    ]);
    expect(tauri.invoke).toHaveBeenCalledWith("inherited_account_folders");
  });

  it("remembers a handled notice across launches, per variable and folder", async () => {
    const claude = { variable: "CLAUDE_CONFIG_DIR", folder: "~/.claude_other", default_folder: "~/.claude" };
    tauri.invoke.mockResolvedValue([claude]);
    markInheritedFolderSeen({ variable: "CLAUDE_CONFIG_DIR", folder: "~/.claude_other", defaultFolder: "~/.claude" });
    expect(await loadInheritedFolders()).toEqual([]);
    // A different folder for the same variable is news again.
    tauri.invoke.mockResolvedValue([{ ...claude, folder: "~/.claude_third" }]);
    expect(await loadInheritedFolders()).toHaveLength(1);
  });

  it("stays quiet outside the desktop app and when storage or the shell fail", async () => {
    tauri.isTauri.mockReturnValue(false);
    expect(await loadInheritedFolders()).toEqual([]);
    tauri.isTauri.mockReturnValue(true);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    tauri.invoke.mockRejectedValue(new Error("denied"));
    expect(await loadInheritedFolders()).toEqual([]);
    warn.mockRestore();
    localStorage.setItem("tamma.desktop.inheritedFolderNotice.v1", "{not json");
    tauri.invoke.mockResolvedValue([{ variable: "CODEX_HOME", folder: "~/.codex_other", default_folder: "~/.codex" }]);
    expect(await loadInheritedFolders()).toHaveLength(1);
  });
});
