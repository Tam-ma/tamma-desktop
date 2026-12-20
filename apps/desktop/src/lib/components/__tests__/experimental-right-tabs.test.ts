import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { i18n } from "../../i18n/i18n.svelte";
import { isMacPlatform } from "../../keybindings";
import { daemon } from "../../stores/daemon.svelte";
import { LAYOUT_STORAGE_KEY, ui } from "../../stores/ui.svelte";

const mac = isMacPlatform(navigator.userAgent);
const press = (key: string, mods: { shift?: boolean } = {}) =>
  fireEvent.keyDown(window, { key, metaKey: mac, ctrlKey: !mac, shiftKey: mods.shift ?? false });

async function renderWithFlags(experimental?: string[]) {
  const transport = new DemoTransport({
    replyDelayMs: 0,
    ...(experimental !== undefined ? { experimental } : {}),
  });
  render(App, { props: { transport } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
}

describe("Experimental gating for Browser and Simulator right-pane tabs", () => {
  beforeEach(() => {
    localStorage.clear();
    i18n.setExperimental([]);
    ui.load();
    ui.zen = false;
    ui.paletteOpen = false;
    ui.attentionBadges.lawh = false;
    ui.attentionBadges.browser = false;
    ui.attentionBadges.simulator = false;
    ui.attentionBadges.diff = false;
  });

  afterEach(() => {
    cleanup();
    daemon.stop();
    i18n.setExperimental([]);
  });

  it("hides Browser and Simulator tabs and command-palette entries by default (and with unrelated flags)", async () => {
    await renderWithFlags(["arabic", "jev"]);

    // Open right pane via ⌘⇧B / Ctrl+Shift+B.
    press("B", { shift: true });
    const pane = await screen.findByTestId("right-pane");

    // Stable tabs are present (Diff / PR stays hidden until toggled on in Settings).
    expect(within(pane).getByRole("tab", { name: "Overview" })).toBeInTheDocument();
    expect(within(pane).getByRole("tab", { name: "Decisions" })).toBeInTheDocument();
    expect(within(pane).queryByRole("tab", { name: "Diff / PR" })).toBeNull();

    // Unfinished tabs and their content frames are absent.
    expect(within(pane).queryByRole("tab", { name: "Browser" })).toBeNull();
    expect(within(pane).queryByRole("tab", { name: "Simulator" })).toBeNull();
    expect(within(pane).queryByTestId("browser-frame")).toBeNull();
    expect(within(pane).queryByTestId("simulator-frame")).toBeNull();

    // Open command palette via ⌘K / Ctrl+K.
    press("k");
    await screen.findByPlaceholderText(/Type a command/);
    expect(screen.getByRole("option", { name: "Open overview" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Open decisions" })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "Open diff / PR" })).toBeNull();
    expect(screen.queryByRole("option", { name: "Open browser preview" })).toBeNull();
    expect(screen.queryByRole("option", { name: "Open simulator" })).toBeNull();
  });

  it("ignores programmatic openRight, setRightTab, attention, and persisted state for disabled tabs", async () => {
    localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify({ rightOpen: true, rightTab: "browser" }));
    ui.load();

    await renderWithFlags([]);
    const pane = await screen.findByTestId("right-pane");

    // Persisted "browser" tab coerces to "overview" without the flag.
    expect(ui.rightTab).toBe("overview");
    expect(within(pane).queryByTestId("browser-frame")).toBeNull();

    // Close the pane and try every store entry point for browser / simulator.
    ui.toggleRight();
    await waitFor(() => expect(screen.queryByTestId("right-pane")).toBeNull());

    ui.setRightTab("browser");
    ui.setRightTab("simulator");
    expect(ui.rightTab).toBe("overview");

    ui.openRight("browser");
    ui.openRight("simulator");
    expect(ui.showRight).toBe(false);
    expect(ui.rightTab).toBe("overview");

    ui.attention("browser");
    ui.attention("simulator");
    expect(ui.showRight).toBe(false);
    expect(ui.attentionBadges.browser).toBe(false);
    expect(ui.attentionBadges.simulator).toBe(false);

    // Even with autoOpen off, disabled tabs must not set attention badges.
    ui.setAutoOpen(false);
    ui.attention("browser");
    ui.attention("simulator");
    expect(ui.attentionBadges.browser).toBe(false);
    expect(ui.attentionBadges.simulator).toBe(false);
  });

  it("shows only Browser when launched with --experimental=browser", async () => {
    await renderWithFlags(["browser"]);
    await waitFor(() => expect(i18n.experimental).toContain("browser"));

    // Command palette exposes Browser preview and keeps Simulator hidden.
    press("k");
    await screen.findByPlaceholderText(/Type a command/);
    const browserOption = screen.getByRole("option", { name: "Open browser preview" });
    expect(screen.queryByRole("option", { name: "Open simulator" })).toBeNull();

    await userEvent.click(browserOption);
    const pane = await screen.findByTestId("right-pane");
    expect(ui.rightTab).toBe("browser");
    expect(within(pane).getByRole("tab", { name: "Browser" })).toBeInTheDocument();
    expect(within(pane).queryByRole("tab", { name: "Simulator" })).toBeNull();
    expect(within(pane).getByTestId("browser-frame")).toBeInTheDocument();
  });

  it("shows only Simulator when launched with --experimental=simulator", async () => {
    await renderWithFlags(["simulator"]);
    await waitFor(() => expect(i18n.experimental).toContain("simulator"));

    // Command palette exposes Simulator and keeps Browser preview hidden.
    press("k");
    await screen.findByPlaceholderText(/Type a command/);
    const simOption = screen.getByRole("option", { name: "Open simulator" });
    expect(screen.queryByRole("option", { name: "Open browser preview" })).toBeNull();

    await userEvent.click(simOption);
    const pane = await screen.findByTestId("right-pane");
    expect(ui.rightTab).toBe("simulator");
    expect(within(pane).getByRole("tab", { name: "Simulator" })).toBeInTheDocument();
    expect(within(pane).queryByRole("tab", { name: "Browser" })).toBeNull();
  });

  it("shows both Browser and Simulator when both flags are enabled and restores persisted rightTab", async () => {
    localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify({ rightOpen: true, rightTab: "browser" }));
    ui.load();

    await renderWithFlags(["browser", "simulator"]);
    await waitFor(() => expect(i18n.experimental).toEqual(expect.arrayContaining(["browser", "simulator"])));

    const pane = await screen.findByTestId("right-pane");
    expect(ui.rightTab).toBe("browser");
    for (const tab of ["Overview", "Decisions", "Browser", "Simulator"]) {
      expect(within(pane).getByRole("tab", { name: tab })).toBeInTheDocument();
    }

    press("k");
    await screen.findByPlaceholderText(/Type a command/);
    expect(screen.getByRole("option", { name: "Open browser preview" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Open simulator" })).toBeInTheDocument();
  });

  it("updates Settings → Appearance → Window & panels auto-open hint based on enabled flags", async () => {
    await renderWithFlags([]);
    ui.showSettings("appearance", "window");
    const panels = await screen.findByTestId("prefs-panels");
    expect(panels).toHaveTextContent("When there is a new decision or diff to look at. Never in focus mode.");
    expect(panels).not.toHaveTextContent(/preview|simulator/i);

    i18n.setExperimental(["browser"]);
    await waitFor(() =>
      expect(panels).toHaveTextContent("When there is a new decision, diff or preview to look at. Never in focus mode."),
    );
    expect(panels).not.toHaveTextContent(/simulator/i);

    i18n.setExperimental(["simulator"]);
    await waitFor(() =>
      expect(panels).toHaveTextContent("When there is a new decision, diff or simulator to look at. Never in focus mode."),
    );
    expect(panels).not.toHaveTextContent(/preview/i);

    i18n.setExperimental(["browser", "simulator"]);
    await waitFor(() =>
      expect(panels).toHaveTextContent(
        "When there is a new decision, diff, preview or simulator to look at. Never in focus mode.",
      ),
    );
  });
});
