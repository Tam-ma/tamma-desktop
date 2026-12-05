import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { handleEffect } from "../../app-effects";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import NewWorkflowConfirm from "./NewWorkflowConfirm.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.activeProjectId = "project";
  ui.pendingNewWorkflow = null;
  ui.drafts = { project: "Original" };
});
afterEach(cleanup);

it.each(["Ignore", "Put it in the message box"])("handles %s without starting a request", async action => {
  handleEffect({ type: "route", route: { route: "new", prefill: { prompt: "Review release", source: "terminal" } }, requiresConfirmation: true }, daemon, ui);
  render(NewWorkflowConfirm);
  expect(await screen.findByRole("alertdialog")).toHaveTextContent("Open link from terminal?");
  await fireEvent.click(screen.getByRole("button", { name: action }));
  expect(ui.draftFor("project")).toBe(action === "Ignore" ? "Original" : "Review release");
  expect(ui.pendingNewWorkflow).toBeNull();
  expect(daemon.state.workflowRuns).toEqual({});
});

// BUG: the message box uses the live default project, but staging a link requires an explicitly selected project.
it.fails("stages an accepted link in the active projectless chat", async () => {
  daemon.state.activeProjectId = null;
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.connection.phase = "connected";
  ui.pendingNewWorkflow = { prompt: "Review release", source: null };
  render(NewWorkflowConfirm);
  expect(daemon.chatProjectId).toBe("default");
  await fireEvent.click(await screen.findByRole("button", { name: "Put it in the message box" }));
  expect(ui.draftFor(daemon.chatProjectId)).toBe("Review release");
});
