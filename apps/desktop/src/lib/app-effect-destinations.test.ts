import { waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { handleEffect } from "./app-effects";
import { announcer } from "./a11y/announcer.svelte";
import { DaemonStore, daemon } from "./stores/daemon.svelte";
import { UiStore, ui } from "./stores/ui.svelte";
import { usage } from "./stores/usage.svelte";
import { updates } from "./stores/updates.svelte";
import { ensureProject } from "./stores/projection";

vi.mock("@tauri-apps/api/core", async load => ({ ...await load<typeof import("@tauri-apps/api/core")>(), invoke: vi.fn() }));
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); announcer.reset(); usage.reset(); updates.phase = "idle"; });

it.each([
  [null, 0, "tamma attach docs"],
  ["another", 7, "tamma attach docs"],
  ["docs", null, "tamma attach docs"],
  ["docs", 0, "tamma attach docs --cursor 0"],
] as const)("hands the terminal menu the selected project's own cursor (%s, %s)", async (workflowId, cursor, expected) => {
  const store = new DaemonStore();
  const view = new UiStore(null);
  store.state.activeProjectId = "docs";
  view.handoff = workflowId ? { workflowId, cursor, tab: "thread", at: 0 } : null;
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  handleEffect({ type: "menu", action: "open_in_terminal" }, store, view);
  await waitFor(() => expect(view.notice?.message).toContain(expected));
  expect(writeText).toHaveBeenCalledWith(expected);
});

it("opens the updates page and displays the native release returned by the menu's check", async () => {
  const view = new UiStore(null);
  vi.mocked(invoke).mockResolvedValueOnce({ version: "0.9.9", notes: "New release", manual: false });
  handleEffect({ type: "menu", action: "check_updates" }, new DaemonStore(), view);
  await waitFor(() => expect(updates.phase).toBe("available"));
  expect(view.settingsSection).toBe("updates");
  expect(updates.release?.version).toBe("0.9.9");
});

it("focuses the workflow composer when the native new-workflow action closes settings", async () => {
  const composer = document.createElement("textarea");
  composer.id = "workflow-composer";
  document.body.append(composer);
  try {
    ui.showSettings("appearance");
    handleEffect({ type: "menu", action: "new_workflow" }, daemon, ui);
    await waitFor(() => expect(composer).toHaveFocus());
    expect(ui.view).toBe("orc");
  } finally {
    composer.remove();
  }
});

it("projects a quota read and subsequent account check into the usage cards' read model", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected request");
    if (args.op.op === "quota_snapshot") return { accounts: [{ instance_id: "docs", projection: { account: "Before" } }] };
    if (args.op.op === "quota_probe" && args.op.instance_id === "docs") return { account: { instance_id: "docs", projection: { account: "After" } } };
    throw new Error("Unexpected quota operation");
  });
  handleEffect({ type: "limits.read" }, daemon, ui);
  await waitFor(() => expect(usage.accounts.map(a => a.label)).toEqual(["Before"]));
  handleEffect({ type: "limits.check", id: "docs" }, daemon, ui);
  await waitFor(() => expect(usage.accounts.map(a => a.label)).toEqual(["After"]));
});

it("announces errors immediately and leaves ordinary notices visible without interrupting speech", () => {
  const store = new DaemonStore();
  const view = new UiStore(null);
  handleEffect({ type: "notice", level: "error", message: "Unavailable" }, store, view);
  expect(announcer.assertive).toContain("Unavailable");
  handleEffect({ type: "notice", level: "info", message: "Recovered" }, store, view);
  expect(view.notice).toEqual({ level: "info", message: "Recovered" });
  expect(announcer.log).toHaveLength(1);
});

it("shows a policy toast only for affected active workflows and clears it once they finish", () => {
  const store = new DaemonStore();
  const view = new UiStore(null);
  const project = ensureProject(store.state, "docs", "Docs");
  project.status = "running";
  const change = { id: "p", at: 1, old: null, new: 81, actor: "you", surface: "desktop" };
  handleEffect({ type: "policy", change }, store, view);
  expect(view.policyToast).toEqual({ change, workflows: ["Docs"] });
  project.status = "idle";
  handleEffect({ type: "policy", change: { ...change, old: 81, new: 80 } }, store, view);
  expect(view.policyToast).toBeNull();
});
