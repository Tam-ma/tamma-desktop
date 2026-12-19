import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushSync } from "svelte";
import { usage } from "../../stores/usage.svelte";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { isMacPlatform } from "../../keybindings";
import { updates } from "../../stores/updates.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

// Pick ⌘ vs Ctrl exactly as the app does (jsdom's UA reflects the host OS).
const mac = isMacPlatform(navigator.userAgent);
const press = (key: string, mods: { shift?: boolean } = {}) =>
  fireEvent.keyDown(window, { key, metaKey: mac, ctrlKey: !mac, shiftKey: mods.shift ?? false });

async function renderShell() {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
}

describe("Locked 4-zone shell", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
  });
  afterEach(() => cleanup());

  it("pauses limit checks when the native window hides and resumes them when reopened", async () => {
    vi.useFakeTimers();
    const previousLive = daemon.state.live;
    const previousLifecycle = daemon.state.lifecycle;
    const stop = vi.fn();
    const start = vi.spyOn(usage, "startChecks").mockReturnValue(stop);
    try {
      render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
      await vi.advanceTimersByTimeAsync(0);
      daemon.connection.phase = "connected";
      daemon.state.live = {state: "connected", daemon: null, reason: null};
      daemon.state.lifecycle = "ready";
      flushSync();
      expect(start).toHaveBeenCalledTimes(1);
      daemon.state.lifecycle = "background";
      flushSync();
      expect(stop).toHaveBeenCalledTimes(1);
      daemon.state.lifecycle = "ready";
      flushSync();
      expect(start).toHaveBeenCalledTimes(2);
    } finally {
      cleanup();
      start.mockRestore();
      daemon.state.live = previousLive;
      daemon.state.lifecycle = previousLifecycle;
      vi.useRealTimers();
    }
  });

  it("renders left nav, center orc canvas with dock, and keeps the right pane collapsed", async () => {
    await renderShell();
    const nav = screen.getByTestId("left-nav");
    expect(within(nav).getByText("Scratch")).toBeInTheDocument();
    expect(within(nav).getByText("TammaDesktop")).toBeInTheDocument();
    expect(within(nav).getByText(/Completed \(1\)/)).toBeInTheDocument();
    for (const label of ["Settings", "Usage", "Tasks", "Reading"]) {
      expect(within(nav).getByRole("button", { name: new RegExp(label) })).toBeInTheDocument();
    }
    expect(screen.getByTestId("subthread-dock")).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: /@astra/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Done sub-threads \(2\)/ })).toBeInTheDocument();
    expect(screen.queryByTestId("right-pane")).toBeNull();
    expect(screen.getByTestId("branch-pill")).toHaveTextContent("PR #2");
    expect(screen.getByRole("button", { name: /Autonomy dial 75/ })).toBeInTheDocument();
  });

  it("⌘B removes the left nav entirely (0 px, no residual rail) and restores it", async () => {
    await renderShell();
    press("b");
    await waitFor(() => expect(screen.queryByTestId("left-nav")).toBeNull());
    expect(document.querySelector("#zone-left")).toBeNull();
    press("b");
    await waitFor(() => expect(screen.getByTestId("left-nav")).toBeInTheDocument());
  });

  it("⌘J collapses the dock to a 1-line live strip; ⌘⇧B opens the right pane", async () => {
    await renderShell();
    press("j");
    await waitFor(() => expect(screen.getByTestId("dock-strip")).toHaveTextContent(/Sub-threads\s*2 running\s*1 waiting/));
    expect(screen.queryByTestId("subthread-dock")).toBeNull();

    press("B", { shift: true });
    const pane = await screen.findByTestId("right-pane");
    for (const tab of ["Overview", "Decisions"]) {
      expect(within(pane).getByRole("tab", { name: new RegExp(tab) })).toBeInTheDocument();
    }
    expect(within(pane).queryByRole("tab", { name: "Diff / PR" })).toBeNull();
    expect(within(pane).queryByRole("tab", { name: "Browser" })).toBeNull();
    expect(within(pane).queryByRole("tab", { name: "Simulator" })).toBeNull();
    // Switch to Decisions: hosted Decisions view has its own "Open in browser",
    // so the toolbar's "Open Externally ↗" steps aside on that tab.
    await userEvent.click(within(pane).getByRole("tab", { name: /Decisions/ }));
    expect(within(pane).queryByRole("button", { name: /Open Externally ↗/ })).toBeNull();
    expect(await within(pane).findByTestId("lawh-open-browser")).toBeInTheDocument();
    expect(within(pane).getByRole("switch", { name: "Auto-open" })).toBeInTheDocument();
  });

  it("⌘\\ Zen hides left, right and bottom together, then restores", async () => {
    await renderShell();
    press("B", { shift: true });
    await screen.findByTestId("right-pane");
    press("\\");
    await waitFor(() => {
      expect(screen.queryByTestId("left-nav")).toBeNull();
      expect(screen.queryByTestId("right-pane")).toBeNull();
      expect(screen.queryByTestId("subthread-dock")).toBeNull();
      expect(screen.queryByTestId("dock-strip")).toBeNull();
    });
    expect(screen.getByTestId("center-canvas")).toBeInTheDocument();
    press("\\");
    await waitFor(() => expect(screen.getByTestId("right-pane")).toBeInTheDocument());
    expect(screen.getByTestId("left-nav")).toBeInTheDocument();
  });

  it("direct sub-thread steering mirrors a silent intervention card into the orc thread", async () => {
    await renderShell();
    await userEvent.click(screen.getByRole("tab", { name: /@kimi/ }));
    const input = screen.getByRole("textbox", { name: "Message @kimi" });
    await userEvent.type(input, "yes, widen bursts to 33 ms{Enter}");
    await waitFor(() => {
      const cards = screen.getAllByTestId("intervention-card");
      expect(cards.some((c) => /Sent directly to @kimi/.test(c.textContent ?? ""))).toBe(true);
    });
    expect(input).toHaveValue("");
  });

  it("opens the command palette with ⌘K", async () => {
    await renderShell();
    press("k");
    expect(await screen.findByPlaceholderText(/Type a command/)).toBeInTheDocument();
    expect(screen.getByText("Check for updates", { selector: "span" })).toBeInTheDocument();
    expect(screen.getByText("Task · D5-1 native shell & 4-zone layout", { selector: "span" })).toBeInTheDocument();
  });

  it("requests quit from the palette", async () => {
    await renderShell();
    const request = vi.spyOn(daemon, "request").mockResolvedValue(null);
    press("k");
    await userEvent.click(await screen.findByRole("option", { name: "Quit Tamma" }));
    expect(request).toHaveBeenCalledWith("quit_ui", {});
    request.mockRestore();
  });

  it.each([
    [1, "1 agent is still working."],
    [2, "2 agents are still working."],
    // The host couldn't ask the service: it says so instead of showing a count.
    [-1, "Tamma could not check whether agents are still working."],
  ] as const)("offers three choices with %i working", async (count, label) => {
    await renderShell();
    const request = vi.spyOn(daemon, "request").mockResolvedValue(null);
    ui.quitCount = count;
    const dialog = within(await screen.findByRole("alertdialog"));
    expect(dialog.getByText(label)).toBeInTheDocument();
    expect(dialog.queryByText(/-1/)).toBeNull();
    expect(dialog.getByRole("button", {name: "Quit"})).toBeInTheDocument();
    expect(dialog.getByRole("button", {name: "Keep running in background"})).toBeInTheDocument();
    await userEvent.click(dialog.getByRole("button", {name: "Cancel"}));
    expect(ui.quitCount).toBeNull();
    // Cancel tells the host, so it can restart the service on its own again.
    expect(request).toHaveBeenCalledWith("quit_ui", { choice: "cancel" });
    request.mockRestore();
  });

  it.each([["Quit", "quit"], ["Keep running in background", "background"]] as const)("%s closes the prompt without also cancelling", async (name, choice) => {
    await renderShell();
    const request = vi.spyOn(daemon, "request").mockResolvedValue(null);
    ui.quitCount = 2;
    const dialog = within(await screen.findByRole("alertdialog"));
    await userEvent.click(dialog.getByRole("button", {name}));
    expect(request).toHaveBeenCalledWith("quit_ui", { choice });
    expect(ui.quitCount).toBeNull();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(request).not.toHaveBeenCalledWith("quit_ui", { choice: "cancel" });
    request.mockRestore();
  });

  it("tells the host when Escape closes the prompt", async () => {
    await renderShell();
    const request = vi.spyOn(daemon, "request").mockResolvedValue(null);
    ui.quitCount = 1;
    await screen.findByRole("alertdialog");
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(ui.quitCount).toBeNull());
    expect(request).toHaveBeenCalledWith("quit_ui", { choice: "cancel" });
    request.mockRestore();
  });

  it("offers Later and Update in the shared working-agents dialog", async () => {
    await renderShell();
    const install = vi.spyOn(updates, "install").mockResolvedValue(undefined);
    try {
      updates.working = 2;
      updates.phase = "confirm";
      const dialog = within(await screen.findByRole("alertdialog"));
      expect(dialog.getByText(/2 agents are still working/)).toBeInTheDocument();
      await userEvent.click(dialog.getByRole("button", { name: "Later" }));
      expect(updates.phase).toBe("ready");
      expect(install).not.toHaveBeenCalled();
      updates.phase = "confirm";
      await userEvent.click(await screen.findByRole("button", { name: "Update" }));
      expect(install).toHaveBeenCalledOnce();
    } finally {
      updates.phase = "idle";
      install.mockRestore();
    }
  });

  it("holds exactly one IPC subscription for the whole shell", async () => {
    await renderShell();
    expect(daemon.subscriptionCount).toBe(1);
  });
});
