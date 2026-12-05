import { invoke } from "@tauri-apps/api/core";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { openExternal } from "../../shell/open-external";
import { updates } from "../../stores/updates.svelte";
import { ui } from "../../stores/ui.svelte";
import QuitDialog from "../shell/QuitDialog.svelte";
import UpdatesPanel from "./UpdatesPanel.svelte";

vi.mock("@tauri-apps/api/core", async importOriginal => ({
  ...await importOriginal<typeof import("@tauri-apps/api/core")>(), invoke: vi.fn(), Channel: class {},
}));
vi.mock("../../shell/open-external", () => ({ openExternal: vi.fn() }));
const call = vi.mocked(invoke);
beforeEach(() => {
  call.mockReset();
  vi.mocked(openExternal).mockReset();
  updates.phase = "idle";
  updates.release = null;
  updates.percent = null;
  ui.quitCount = null;
});
afterEach(cleanup);

it("retries a failed check, reports progress, and confirms active work before restarting", async () => {
  call.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce({ version: "2.0", notes: "Release notes", manual: false });
  render(UpdatesPanel);
  render(QuitDialog);
  await fireEvent.click(screen.getByTestId("updates-check"));
  expect(await screen.findByText("Couldn’t check for updates.")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("updates-retry"));
  expect(await screen.findByText("Release notes")).toBeInTheDocument();
  call.mockRejectedValueOnce(new Error("interrupted"));
  await fireEvent.click(screen.getByTestId("updates-download"));
  expect(await screen.findByText("Couldn’t download or verify the update.")).toBeInTheDocument();
  let progress!: { onmessage(value: number): void };
  let finish!: () => void;
  call.mockImplementationOnce(async (_command, args) => {
    progress = (args as { progress: typeof progress }).progress;
    return new Promise<void>(resolve => { finish = resolve; });
  });
  await fireEvent.click(screen.getByTestId("updates-retry"));
  expect(screen.getByRole("progressbar")).not.toHaveAttribute("value");
  progress.onmessage(42);
  expect(await screen.findByText("42%")).toBeInTheDocument();
  finish();
  call.mockRejectedValueOnce(new Error("install failed")).mockResolvedValueOnce(2);
  await fireEvent.click(await screen.findByTestId("updates-install"));
  expect(await screen.findByText("Couldn’t finish the update. Try again.")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("updates-retry"));
  expect(await screen.findByRole("alertdialog")).toHaveTextContent("2");
  expect(call).not.toHaveBeenCalledWith("plugin:process|restart");
  call.mockResolvedValueOnce(null).mockResolvedValueOnce(null);
  await fireEvent.click(screen.getByRole("button", { name: "Update" }));
  await waitFor(() => expect(call).toHaveBeenLastCalledWith("plugin:process|restart"));
  expect(call).toHaveBeenCalledWith("install_update", { confirmed: true });
});

it("reopens the release page after an external-link error", async () => {
  call.mockResolvedValueOnce({ version: "2.1", notes: null, manual: true });
  vi.mocked(openExternal).mockRejectedValueOnce(new Error("unavailable")).mockResolvedValueOnce(null);
  render(UpdatesPanel);
  await fireEvent.click(screen.getByTestId("updates-check"));
  const download = await screen.findByTestId("updates-download");
  await fireEvent.click(download);
  expect(await screen.findByText("Couldn’t open the download page.")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("updates-retry"));
  expect(screen.getByTestId("updates-download")).toBeEnabled();
  expect(openExternal).toHaveBeenLastCalledWith("https://github.com/Tam-ma/tamma-desktop/releases/latest");
});
