import { invoke } from "@tauri-apps/api/core";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { initialDaemonState } from "../../../stores/reducer";
import ProvidersSettingsPanel from "../ProvidersSettingsPanel.svelte";
import { loadInheritedFolders } from "./inheritedFolders";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: vi.fn() }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

it("dismisses one inherited account folder and offers the next without creating either account", async () => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  const created: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if ("op" in args && args.op.op === "provider_account_register") created.push(args.op.op);
    return {};
  });
  vi.mocked(invoke).mockImplementation(async cmd => cmd === "inherited_account_folders" ? [
    { variable: "CODEX_HOME", folder: "/fixtures/codex", default_folder: "~/.codex" },
    { variable: "CLAUDE_CONFIG_DIR", folder: "/fixtures/claude" },
  ] : []);
  render(ProvidersSettingsPanel);
  const [dismiss] = await screen.findAllByTestId("providers-inherited-dismiss");
  await fireEvent.click(dismiss!);
  await waitFor(() => expect(screen.queryByText(/\/fixtures\/codex/)).toBeNull());
  expect((await loadInheritedFolders()).map(f => f.folder)).toEqual(["/fixtures/claude"]);
  await fireEvent.click(screen.getByTestId("providers-inherited-dismiss"));
  expect(screen.queryByTestId("providers-inherited-dismiss")).toBeNull();
  expect(await loadInheritedFolders()).toEqual([]);
  expect(created).toEqual([]);
});
