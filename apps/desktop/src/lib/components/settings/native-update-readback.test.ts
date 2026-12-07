import { invoke } from "@tauri-apps/api/core";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { updates } from "../../stores/updates.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import UpdatesPanel from "./UpdatesPanel.svelte";
import CliInstallPanel from "./CliInstallPanel.svelte";
import AgyUpdates from "./providers/AgyUpdates.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => false }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.mocked(invoke).mockReset(); });

it("offers another check when the native updater reports the current version", async () => {
  updates.phase = "idle";
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce({ version: "2", notes: "New build" });
  render(UpdatesPanel);
  await fireEvent.click(screen.getByTestId("updates-check"));
  expect(await screen.findByText(i18n.t("updates.current"))).toBeVisible();
  await fireEvent.click(screen.getByTestId("updates-check"));
  expect(await screen.findByText("New build")).toBeVisible();
  expect(screen.queryByText(i18n.t("updates.current"))).toBeNull();
});

it("shows the shell path hint when an installed binary is outside the current PATH", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async command => command === "cli_install_status" ? {
    platform: "linux", installed: true, bundledAvailable: true, bundledPath: "/fixtures/package/tamma", installedPath: "/fixtures/bin/tamma",
    pathHint: "Add the example folder to PATH.", onPath: false, targetOptions: [],
  } : []);
  render(CliInstallPanel);
  expect(await screen.findByText("Add the example folder to PATH.")).toBeVisible();
  expect(screen.getByTestId("cli-install-panel")).toHaveTextContent("/fixtures/bin/tamma");
});

it.each([new Error("Update refused"), "Update refused"])("keeps the current agy version on a refusal and refreshes after retry", async failure => {
  let attempts = 0;
  const observed: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args) || !("instance_id" in args.op) || args.op.instance_id !== "docs") throw new Error("Wrong account");
    if (args.op.op === "provider_agy_version") return { installed: attempts < 2 ? "1" : "2", hint_read: false };
    if (args.op.op === "provider_agy_hint") throw new Error("Hint unavailable");
    if (args.op.op !== "provider_agy_update") throw new Error("Wrong operation");
    if (++attempts === 1) throw failure;
    return { installed: "2" };
  });
  render(AgyUpdates, { instanceId: "docs", onUpdated: async () => { observed.push("docs"); } });
  const button = await screen.findByTestId("agy-update-btn");
  await fireEvent.click(button);
  expect(await screen.findByRole("alert")).toHaveTextContent("Update refused");
  expect(screen.getByTestId("agy-version")).toHaveTextContent("1");
  await fireEvent.click(button);
  expect(await screen.findByTestId("agy-updated")).toHaveTextContent("2");
  expect(screen.getByTestId("agy-version")).toHaveTextContent("2");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(observed).toEqual(["docs"]);
});
