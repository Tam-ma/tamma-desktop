import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../ipc/demo-transport";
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

  it("opens Providers from LeftNav, adds an API-key provider and a local Ollama provider, and navigates all sections", async () => {
    await renderShell();
    const nav = screen.getByTestId("left-nav");
    await userEvent.click(within(nav).getByRole("button", { name: /^Providers/ }));

    const hub = await screen.findByTestId("settings-hub");
    expect(within(hub).getByTestId("providers-settings")).toBeInTheDocument();
    await waitFor(() => expect(within(hub).getByTestId("provider-card-claude-max")).toBeInTheDocument());

    // Open catalog and add a local Ollama provider (zero paid account needed).
    await userEvent.click(within(hub).getByTestId("add-provider-toggle"));
    await userEvent.click(await within(hub).findByTestId("catalog-ollama"));
    const form = await within(hub).findByTestId("add-provider-form");
    expect(within(form).getByTestId("provider-baseurl-input")).toHaveValue("http://127.0.0.1:11434");
    await userEvent.click(within(form).getByTestId("provider-submit"));
    await waitFor(() => expect(within(hub).getByTestId("provider-card-ollama-local")).toBeInTheDocument());

    // Filter settings sidebar and switch to Tamma AI (clearly separated optional cloud section).
    const search = within(hub).getByTestId("settings-search");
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
