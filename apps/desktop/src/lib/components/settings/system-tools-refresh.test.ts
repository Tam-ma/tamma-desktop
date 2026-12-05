import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { SystemToolDetection } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { TOOLS_REFRESHED_EVENT } from "./providers/toolRefresh";
import SystemToolsPanel from "./SystemToolsPanel.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const git: SystemToolDetection = {
  id: "git", binaryName: "git", installed: true, binaryPath: "/test/bin/git", checkedAtMs: 1,
};

it("recovers from a failed initial scan when the person checks again", async () => {
  let resolve!: (items: SystemToolDetection[]) => void;
  const previousPhase = daemon.connection.phase;
  daemon.connection.phase = "connected";
  let refreshed = false;
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command === "daemon_call" && "op" in args && args.op.op === "provider_tools_refresh") {
      refreshed = args.op.force === true;
      return {};
    }
    if (command !== "detect_system_tools") throw new Error("unexpected command");
    if (refreshed) return [git];
    return new Promise<SystemToolDetection[]>(done => { resolve = done; });
  });
  try {
    render(SystemToolsPanel);
    expect(screen.getByRole("status")).toBeVisible();
    expect(screen.getByTestId("system-tools-refresh")).toBeDisabled();
    resolve([]);
    await screen.findByRole("list");
    vi.mocked(daemon.request).mockRejectedValueOnce(new Error("scan offline"));
    window.dispatchEvent(new Event(TOOLS_REFRESHED_EVENT));
    expect(await screen.findByRole("alert")).toBeVisible();
    await fireEvent.click(screen.getByTestId("system-tools-refresh"));
    const row = await screen.findByTestId("system-tool-row-git");
    expect(row).toHaveAttribute("data-installed", "true");
    expect(within(row).getByTitle("/test/bin/git")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  } finally {
    daemon.connection.phase = previousPhase;
  }
});

it("shows unknown tools from a newer host without offering install steps for them", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue([
    { ...git, binaryPath: null },
    { id: "new-tool", binaryName: "tool-cli", installed: false, checkedAtMs: 2 },
  ]);
  render(SystemToolsPanel);
  const row = await screen.findByTestId("system-tool-row-new-tool");
  expect(row).toHaveTextContent("new-tool");
  expect(row).toHaveTextContent("tool-cli");
  expect(row).toHaveAttribute("data-installed", "false");
  expect(within(row).queryByRole("button")).toBeNull();
  expect(screen.queryByTestId("tool-install-help-git")).toBeNull();
});
