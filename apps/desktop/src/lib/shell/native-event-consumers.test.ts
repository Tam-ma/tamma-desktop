import { describe, expect, it } from "vitest";
import { handleEffect } from "../app-effects";
import type { DaemonEvent, DeepLinkRoute } from "../ipc/types";
import { DaemonStore } from "../stores/daemon.svelte";
import { applyBatch } from "../stores/reducer";
import { UiStore } from "../stores/ui.svelte";

function session() {
  const daemon = new DaemonStore();
  const ui = new UiStore(null);
  const send = (...batch: DaemonEvent[]) => {
    for (const effect of applyBatch(daemon.state, batch)) handleEffect(effect, daemon, ui);
  };
  const link = (route: DeepLinkRoute) => send({ kind: "shell.deep_link", route, requiresConfirmation: route.route === "new" });
  return { daemon, ui, send, link };
}

describe("native events consumed by desktop navigation", () => {
  it("keeps both empty and populated new-work requests as drafts awaiting confirmation", () => {
    const { daemon, ui, link } = session();
    link({ route: "new", prefill: {} });
    expect(ui.pendingNewWorkflow).toEqual({ prompt: "", source: null });
    link({ route: "new", prefill: { prompt: "Review this", source: "terminal" } });
    expect(ui.pendingNewWorkflow).toEqual({ prompt: "Review this", source: "terminal" });
    expect(daemon.state.workflowRuns).toEqual({});
  });

  it("opens a particular decision from the inbox and preserves the requested focus", () => {
    const { ui, link } = session();
    link({ route: "inbox" });
    expect(ui.view).toBe("inbox");
    expect(ui.focusDecision).toBeNull();
    link({ route: "inbox", decisionId: "first" });
    expect(ui.focusDecision).toBe("first");
    link({ route: "decision", decisionId: "second" });
    expect([ui.rightOpen, ui.rightTab, ui.focusDecision]).toEqual([true, "lawh", "second"]);
  });

  it("restores the chosen settings page from a menu action or link", () => {
    const { ui, send, link } = session();
    ui.showSettings("devices", "devices");
    ui.closeView();
    link({ route: "settings" });
    expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "devices", "devices"]);
    send({ kind: "shell.menu", action: "inbox" });
    expect(ui.view).toBe("inbox");
    send({ kind: "shell.menu", action: "settings" });
    expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "devices", "devices"]);
    send({ kind: "shell.menu", action: "command_palette" });
    expect(ui.paletteOpen).toBe(true);
  });

  it("retains the quit count until the native prompt closes", () => {
    const { ui, send } = session();
    send({ kind: "shell.quit_prompt", count: 3 });
    expect(ui.quitCount).toBe(3);
    send({ kind: "shell.quit_prompt_closed" });
    expect(ui.quitCount).toBeNull();
  });

  it("shows actionable feedback for an absent workflow and for a rejected link", () => {
    const { ui, send, link } = session();
    send({ kind: "shell.menu", action: "open_in_terminal" });
    expect(ui.notice).toEqual({ level: "info", message: "Select a workflow to open it in a terminal." });
    link({ route: "workflow", workflowId: "absent", view: "thread" });
    expect(ui.notice).toEqual({ level: "error", message: "Unknown workflow absent" });
    send({ kind: "shell.deep_link_rejected", code: "INVALID_ROUTE", message: "Invalid route" });
    expect(ui.notice).toEqual({ level: "error", message: "Link rejected: Invalid route" });
  });
});
