import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import { ar } from "../i18n/catalog.ar";
import { en } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import { daemon } from "../stores/daemon.svelte";
import { addPathResult } from "../shell/add-project";
import { plainErrorText, toTransportError, TransportError } from "./transport";

const RAW = /reported an error|-32[0-7]\d\d/;

describe("no raw JSON-RPC codes in UI errors", () => {
  it("strips an older shell's prefix and bare JSON-RPC numbers from every host error", () => {
    for (const code of [-32700, -32600, -32601, -32602, -32603, -32005, -32010, -32013]) {
      const shown = toTransportError({ code: "DAEMON.RPC_ERROR", message: `Tamma reported an error ${code}: Choose a folder` }).message;
      expect(shown).toBe("Choose a folder");
      expect(shown).not.toMatch(RAW);
    }
    expect(plainErrorText("Tamma is busy (-32005).")).toBe("Tamma is busy.");
    expect(plainErrorText("Choose a folder you own")).toBe("Choose a folder you own");
  });

  it("no catalog string and no UI source string carries one", () => {
    for (const text of [...Object.values(en), ...Object.values(ar)]) expect(text).not.toMatch(RAW);
    const files: string[] = [];
    const walk = (dir: string) => {
      for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) { if (name !== "__tests__" && name !== "test") walk(path); }
        else if (/\.(ts|svelte)$/.test(name) && !/\.test\.ts$/.test(name)) files.push(path);
      }
    };
    walk(join(__dirname, ".."));
    // Only the strip helpers name the old prefix, to remove it.
    const allowed = ["transport.ts", "AddProviderInstanceDialog.logic.ts"];
    for (const file of files) {
      if (allowed.some((a) => file.endsWith(a))) continue;
      expect(readFileSync(file, "utf8"), file).not.toMatch(/Tamma reported an error/);
    }
  });

  it("adding a folder Tamma refuses shows the plain reason, never the code", async () => {
    i18n.setLocale("en");
    daemon.connection.phase = "connected";
    daemon.state.live = { state: "connected", daemon: null, reason: null };
    for (const [code, key] of [
      ["PROJECT.NOT_REPO_ROOT", "project.add.notRepoRoot"],
      ["PROJECT.FOLDER_REFUSED", "project.add.folderRefused"],
      ["PROJECT.GIT_UNREADABLE", "project.add.gitUnreadable"],
    ] as const) {
      vi.spyOn(daemon, "call").mockRejectedValueOnce(new TransportError(code, "Tamma reported an error -32602: raw"));
      const { added, notice } = await addPathResult("/srv/work/notes");
      expect(added).toBe(false);
      expect(notice?.message).toBe(en[key]);
      expect(notice?.message).not.toMatch(RAW);
    }
    // A folder without Git is added like any other: no error, no notice.
    vi.spyOn(daemon, "call").mockResolvedValueOnce({ project_id: "p-notes", name: "notes", path: "/srv/work/notes", git_identity_warning: null });
    expect(await addPathResult("/srv/work/notes")).toEqual({ added: true, projectId: "p-notes" });
    vi.restoreAllMocks();
  });
});
