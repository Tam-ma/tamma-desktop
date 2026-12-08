/**
 * The notice that per-action custom levels were removed stays on screen until the person
 * dismisses it, and is not replaced by other notices.
 */
import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import CustomLevelsNotice from "../status/CustomLevelsNotice.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

describe("custom levels removed notice", () => {
  beforeEach(() => {
    localStorage.clear();
    daemon.customLevelsRemovedAt = null;
    ui.notice = null;
  });
  afterEach(() => {
    cleanup();
    daemon.customLevelsRemovedAt = null;
  });

  it("persists until dismissed, survives other notices and a restart, then stays dismissed", async () => {
    render(CustomLevelsNotice);
    expect(screen.queryByTestId("custom-levels-notice")).toBeNull();

    daemon.customLevelsRemovedAt = "2026-12-01T10:00:00.000Z";
    const notice = await screen.findByTestId("custom-levels-notice");
    expect(notice).toHaveTextContent("Per-action custom levels were removed; Tamma now uses its built-in levels.");

    // Another notice does not replace it.
    ui.notice = { level: "info", message: "Something else" };
    expect(screen.getByTestId("custom-levels-notice")).toBeInTheDocument();

    // A restart (new mount) still shows it.
    cleanup();
    render(CustomLevelsNotice);
    await userEvent.click(await screen.findByTestId("custom-levels-notice-dismiss"));
    expect(screen.queryByTestId("custom-levels-notice")).toBeNull();

    cleanup();
    render(CustomLevelsNotice);
    expect(screen.queryByTestId("custom-levels-notice")).toBeNull();
  });

  it("links to the built-in levels", async () => {
    daemon.customLevelsRemovedAt = "2026-12-01T10:00:00.000Z";
    render(CustomLevelsNotice);
    await userEvent.click(await screen.findByRole("button", { name: "See what runs at your level" }));
    expect(ui.settingsSection).toBe("automation");
    expect(ui.settingsPage).toBe("autonomy");
  });
});
