import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { StartTransport } from "../../../test/fixtures/start-transport";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { tutorial } from "../../stores/tutorial.svelte";
import { ui } from "../../stores/ui.svelte";
import { parseTutorialStatus } from "../../tutorial/model";
import { resetFocusRefresh, TOOLS_REFRESHED_EVENT } from "../settings/providers/toolRefresh";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  ui.view = "orc";
  tutorial.status = null;
  tutorial.index = 0;
  tutorial.mode = "full";
  resetFocusRefresh();
});
afterEach(() => {
  cleanup();
  daemon.stop();
  tutorial.status = null;
  ui.view = "orc";
  vi.restoreAllMocks();
});

it.each([
  [false, 0, "Start the tutorial", "full", 1],
  [false, 2, "Continue the tutorial", "full", 3],
  [true, 2, "See what changed", "update", 2],
] as const)("opens the paused tutorial at the applicable screen (%s, %i)", async (update, index, label, mode, next) => {
  tutorial.status = parseTutorialStatus({ completed: false, needs_update: update, automation_paused: true });
  tutorial.index = index;
  render(App, { transport: new StartTransport([{ ok: false, code: "START.TIMEOUT", reason: "Offline" }]), firstRun: false });
  await fireEvent.click(screen.getByRole("button", { name: label }));
  const view = await screen.findByTestId("automation-tutorial");
  expect(view).toHaveAttribute("data-mode", mode);
  expect(view).toHaveAttribute("data-screen", String(next));
  expect(screen.queryByTestId("tutorial-banner")).toBeNull();
});

it("announces a tool refresh to settings when the app regains focus and removes the listener on close", async () => {
  const refreshed = vi.fn();
  window.addEventListener(TOOLS_REFRESHED_EVENT, refreshed);
  try {
    const view = render(App, { transport: new StartTransport([{ ok: true }]), firstRun: false });
    await waitFor(() => expect(daemon.isLive).toBe(true));
    await fireEvent.focus(window);
    await waitFor(() => expect(refreshed).toHaveBeenCalledTimes(1));
    await fireEvent.focus(window);
    expect(refreshed).toHaveBeenCalledTimes(1);
    view.unmount();
    resetFocusRefresh();
    await fireEvent.focus(window);
    expect(refreshed).toHaveBeenCalledTimes(1);
  } finally {
    window.removeEventListener(TOOLS_REFRESHED_EVENT, refreshed);
  }
});

it.each([[0, "Work may still be running."], [1, "1 active task is running."]] as const)(
  "keeps the CLI daemon connected when the restart warning is cancelled with count %i", async (count, warning) => {
    const transport = new StartTransport([{ ok: true }]);
    const info = await transport.connect();
    const status = info.daemonStatus!;
    vi.spyOn(transport, "connect").mockResolvedValue({
      ...info, daemonStatus: { ...status, daemon: { ...status.daemon!, userSessionVerified: false } },
    });
    const restarts: boolean[] = [];
    vi.spyOn(transport, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "daemon_restart" && "confirmed" in args) {
        restarts.push(args.confirmed);
        if (restarts.length === 1) throw new Error("Service is busy");
        return { outcome: "needs_confirm", activeCount: count };
      }
      throw new Error("Request unavailable");
    });
    render(App, { transport, firstRun: false });
    await fireEvent.click(await screen.findByTestId("restart-tamma-btn"));
    expect(await screen.findByTestId("restart-tamma-error")).toHaveTextContent("Service is busy");
    await fireEvent.click(screen.getByTestId("restart-tamma-btn"));
    expect(await screen.findByTestId("restart-tamma-warning")).toHaveTextContent(warning);
    await fireEvent.click(screen.getByTestId("restart-tamma-cancel"));
    expect(screen.getByTestId("restart-tamma-btn")).toBeEnabled();
    expect(screen.queryByTestId("restart-tamma-warning")).toBeNull();
    expect(screen.queryByTestId("restart-tamma-error")).toBeNull();
    expect(daemon.needsDesktopRestart).toBe(true);
    expect(restarts).toEqual([false, false]);
  },
);
