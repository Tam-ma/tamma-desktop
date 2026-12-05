import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import * as clipboard from "../../shell/handoff";
import * as external from "../../shell/open-external";
import { daemon } from "../../stores/daemon.svelte";
import ToolInstallHelp from "./ToolInstallHelp.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

it.each([true, false])("offers the file picker in compact=%s mode and respects its disabled state", async compact => {
  const chosen: string[] = [];
  const props = { tool: "git" as const, os: "linux" as const, compact, onChooseFile: () => { chosen.push("git"); } };
  const view = render(ToolInstallHelp, { props: { ...props, disabled: true } });
  expect(screen.getByTestId("tool-choose-file-git")).toBeDisabled();
  expect(screen.queryByTestId("tool-install-copy-git")).toBeNull();
  await view.rerender({ ...props, disabled: false });
  await fireEvent.click(screen.getByTestId("tool-choose-file-git"));
  expect(chosen).toEqual(["git"]);
});

it.each([new Error("Browser refused"), "Browser refused"])("reports an external-opening error and clears it on a successful retry", async error => {
  daemon.connection.platform = "linux";
  vi.spyOn(external, "openExternal").mockRejectedValueOnce(error).mockResolvedValueOnce(null);
  render(ToolInstallHelp, { props: { tool: "bun", searched: ["/tools"] } });
  expect(screen.queryByTestId("tool-install-commands-bun")).toBeNull();
  expect(screen.getByTitle("/tools")).toBeVisible();
  await fireEvent.click(screen.getByTestId("tool-install-docs-bun"));
  expect(screen.getByRole("alert")).toHaveTextContent("Browser refused");
  await fireEvent.click(screen.getByTestId("tool-install-docs-bun"));
  expect(screen.queryByRole("alert")).toBeNull();
});

it("keeps the latest clipboard result when an older request resolves after it", async () => {
  vi.useFakeTimers();
  const copy = vi.spyOn(clipboard, "copyText");
  let finish!: (ok: boolean) => void;
  copy.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; })).mockResolvedValue(true);
  const view = render(ToolInstallHelp, { props: { tool: "git", os: "macos" } });
  const [first, second] = screen.getAllByTestId("tool-install-copy-git");
  await fireEvent.click(first!);
  await fireEvent.click(second!);
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByRole("status")).toHaveTextContent("brew install git");
  finish(false);
  await tick();
  expect(screen.getByRole("status")).toHaveTextContent("brew install git");
  await vi.advanceTimersByTimeAsync(1500);
  expect(screen.getByRole("status").textContent?.trim()).toBe("");
  first!.click();
  second!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByRole("status")).toHaveTextContent("brew install git");
  view.unmount();
  await vi.advanceTimersByTimeAsync(1500);
  expect(screen.queryByRole("status")).toBeNull();
});
