import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { ui } from "../../stores/ui.svelte";

async function renderShell() {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
}

describe("Unified Settings hub & AI Providers configuration", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.view = "orc";
  });

  afterEach(() => cleanup());

  it("opens local settings first and searches across groups", async () => {
    await renderShell();
    ui.openSettings();
    const hub = await screen.findByTestId("settings-hub");
    expect(within(hub).getByTestId("providers-settings")).toBeInTheDocument();
    const providers = within(hub).getByTestId("settings-nav-providers");
    providers.focus();
    await userEvent.keyboard("{ArrowDown}");
    expect(within(hub).getByTestId("settings-nav-general")).toHaveFocus();
    expect(providers).toHaveAttribute("aria-current", "page");
    await userEvent.keyboard("{Enter}");
    expect(within(hub).getByTestId("settings-content")).toHaveAttribute("data-section", "general");
    const search = within(hub).getByTestId("settings-search");
    await userEvent.type(search, "  BRANCH  ");
    await userEvent.click(within(hub).getByTestId("settings-nav-projects"));
    expect(within(hub).getByTestId("settings-content")).toHaveAttribute("data-section", "projects");
    await userEvent.clear(search);

    await userEvent.type(search, "tamma");
    expect(within(hub).queryByTestId("settings-nav-keybindings")).toBeNull();
    await userEvent.click(within(hub).getByTestId("settings-nav-tamma-ai"));
    expect(await within(hub).findByTestId("tamma-ai-panel")).toBeInTheDocument();

    // Clear search and switch to General & Appearance (no Tamma AI clutter at top).
    await userEvent.clear(search);
    await userEvent.click(within(hub).getByTestId("settings-nav-general"));
    const prefs = await within(hub).findByTestId("preferences");
    expect(within(prefs).queryByTestId("tamma-ai-panel")).toBeNull();
  });
});
