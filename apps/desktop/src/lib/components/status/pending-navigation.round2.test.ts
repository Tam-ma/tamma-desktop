import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "../canvas/Composer.svelte";
import LeftNav from "../nav/LeftNav.svelte";
import RightPane from "../right/RightPane.svelte";
import ReadingRoom from "../views/ReadingRoom.svelte";
import StatusBar from "./StatusBar.svelte";

function decision(id: string, at: number) {
  return normalizeLawhDecision({ decisionId: id, projectId: "project", wording: { title: id } }, undefined, at)!;
}
beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.approvals = [];
  daemon.connection.native = false;
  daemon.connection.phase = "idle";
  ui.setRightTab("lawh");
  ui.focusDecision = null;
  reversible.clear();
});
afterEach(() => {
  cleanup();
  reversible.clear();
  ui.jumpTarget = null;
  ui.closeView();
});

function chatEvent(seq: number, type: string, payload: Record<string, unknown>) {
  applyStoredEvents(daemon.state, [{
    seq: String(seq), event_id: "chat-" + seq, type, schema_version: 1, tags: [],
    recorded_at: "2026-12-13T01:59:54Z", correlation_id: "chat", payload,
  }], false, []);
}

it("shows an Orchestrator question in every pending count and takes the person to the right chat to reply", async () => {
  chatEvent(1, "PROJECT.REGISTRATION.RECORDED", { projectId: "project", name: "Current" });
  chatEvent(2, "PROJECT.REGISTRATION.RECORDED", { projectId: "other", name: "GridCalc" });
  render(StatusBar);
  render(LeftNav);
  render(ReadingRoom);
  render(RightPane);
  render(Composer);
  const room = within(screen.getByTestId("reading-room"));
  const pane = within(screen.getByTestId("right-pane"));
  const flag = screen.getByTestId("escalation-badge");
  const question = "Should Sort Z to A keep blanks last?";
  chatEvent(3, "ORC.MESSAGE.APPENDED", { projectId: "other", text: question, author: "orc", messageId: "q", asks: true });
  await tick();
  const waiting = screen.getByRole("button", { name: "Waiting on you (1)" });
  expect(waiting).toBeVisible();
  expect(flag).toHaveTextContent("1");
  expect(screen.getByTestId("nav-view-inbox")).toHaveAccessibleName("Reading (1 pending)");
  expect(screen.getByTestId("project-row-other")).toHaveTextContent("Needs you");
  expect(screen.getByTestId("project-row-project")).not.toHaveTextContent("Needs you");
  expect(pane.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
  expect(pane.getByText(question)).toBeVisible();
  expect(room.getByRole("button", { name: /Pending/ })).toHaveTextContent("1");
  expect(room.getByRole("button", { name: /^All/ })).toHaveTextContent("1");
  expect(room.queryByTestId("reading-empty")).toBeNull();
  await fireEvent.click(flag);
  expect(ui.view).toBe("inbox");
  await fireEvent.click(room.getByRole("button", { name: /Decided/ }));
  expect(room.queryByText(question)).toBeNull();
  await fireEvent.click(room.getByRole("button", { name: /^All/ }));
  await fireEvent.click(room.getByRole("button", { name: /Reply in chat/ }));
  expect(ui.view).toBe("orc");
  expect(daemon.state.activeProjectId).toBe("other");
  expect(ui.jumpTarget).toBe("chat-3");
  expect(screen.getByTestId("composer-input")).toHaveFocus();

  daemon.selectProject("project");
  ui.openView("tasks");
  await fireEvent.click(waiting);
  expect(ui.view).toBe("orc");
  expect(daemon.state.activeProjectId).toBe("other");
  expect(screen.getByTestId("composer-input")).toHaveFocus();
  chatEvent(4, "ORC.MESSAGE.SUBMITTED", { projectId: "other", text: "Yes.", author: "user" });
  await tick();
  expect(screen.queryByTestId("status-approvals")).toBeNull();
  expect(flag).toHaveTextContent("0");
  expect(screen.getByTestId("project-row-other")).not.toHaveTextContent("Needs you");
  expect(screen.getByTestId("nav-view-inbox")).toHaveAccessibleName("Reading");
  expect(room.getByTestId("reading-empty")).toBeVisible();
  expect(pane.queryByTestId("right-tab-lawh-count")).toBeNull();
});

it("counts one question per chat alongside decisions and tool approvals", async () => {
  daemon.state.decisions = [decision("gate", 1)];
  daemon.approvals = [{ turnId: "turn", requestId: "tool", projectId: "project", subThreadId: null, toolName: "Write", detail: "file", summary: "file", expiresAt: null }];
  chatEvent(1, "ORC.MESSAGE.APPENDED", { projectId: "project", text: "First?", asks: true });
  chatEvent(2, "ORC.MESSAGE.APPENDED", { projectId: "project", text: "Second?", asks: true });
  chatEvent(3, "ORC.MESSAGE.APPENDED", { projectId: "other", text: "Another?", asks: true });
  render(StatusBar);
  render(ReadingRoom);
  expect(screen.getByTestId("escalation-badge")).toHaveTextContent("4");
  expect(screen.getByRole("button", { name: "Waiting on you (4)" })).toBeVisible();
  expect(screen.getByRole("button", { name: /Pending/ })).toHaveTextContent("4");
  expect(screen.queryByText("First?")).toBeNull();
  expect(screen.getByText("Second?")).toBeVisible();
  chatEvent(4, "ORC.MESSAGE.SUBMITTED", { projectId: "project", text: "Yes." });
  await tick();
  expect(screen.getByTestId("escalation-badge")).toHaveTextContent("3");
  expect(screen.queryByText("Second?")).toBeNull();
  expect(screen.getByText("Another?")).toBeVisible();
});

it("counts the open chat question and a released card separately until each is answered", async () => {
  const projectId = "project";
  chatEvent(1, "ORC.TRIGGER.RECEIVED", { projectId, messageId: "wake", workflowId: "work", kind: "run.asks" });
  chatEvent(2, "ORC.MESSAGE.APPENDED", { projectId, inReplyTo: "wake", text: "Proceed?", asks: true });
  chatEvent(3, "LAWH.DECISION.PUBLISHED", { projectId, decisionId: "card", taskKind: "escalation", title: "Proceed?", options: [{ id: "yes", label: "Yes" }] });
  chatEvent(4, "WORKFLOW.RUN.WAITING", { project_id: projectId, workflow_id: "work", gate: "escalation", waiting_on: "person", asked_by: "orchestrator" });
  render(StatusBar);
  const flag = screen.getByTestId("escalation-badge");
  expect(flag).toHaveTextContent("2");
  expect(screen.getByRole("button", { name: "Waiting on you (2)" })).toBeVisible();
  chatEvent(5, "LAWH.DECISION.LOCKED", { decisionId: "card", optionId: "yes" });
  await tick();
  expect(flag).toHaveTextContent("1");
  expect(screen.getByRole("button", { name: "Waiting on you (1)" })).toBeVisible();
  chatEvent(6, "ORC.MESSAGE.SUBMITTED", { projectId, text: "Yes." });
  await tick();
  expect(flag).toHaveTextContent("0");
});

it("opens the oldest pending decision, then updates all three badges when it settles", async () => {
  const newest = decision("more-recent", 20);
  const oldest = decision("oldest", 5);
  daemon.state.decisions = [newest, oldest];
  render(StatusBar);
  render(ReadingRoom);
  render(RightPane);
  const room = within(screen.getByTestId("reading-room"));
  const badge = screen.getByTestId("escalation-badge");
  function counts() {
    return [
      badge.textContent?.trim(),
      room.getByRole("button", { name: /Pending/ }).textContent?.match(/\d+/)?.[0],
      screen.queryByTestId("right-tab-lawh-count")?.textContent ?? "0",
    ];
  }
  expect(counts()).toEqual(["2", "2", "2"]);
  await fireEvent.click(badge);
  expect(ui.focusDecision).toBe(oldest.id);
  expect(ui.view).toBe("inbox");
  expect(room.getByTestId("decision-oldest")).toContainElement(document.activeElement as HTMLElement);
  await fireEvent.click(badge);
  expect(ui.view).toBe("inbox");
  daemon.state.decisions = [newest, { ...oldest, status: "decided", lawhStatus: "answered" }];
  await tick();
  expect(counts()).toEqual(["1", "1", "1"]);
  daemon.state.decisions = [];
  await tick();
  await fireEvent.click(badge);
  expect(counts()).toEqual(["0", "0", "0"]);
  expect(room.getByTestId("reading-empty")).toBeVisible();
});

// Regression guard (fixed on main): previously the Decisions pane lists pending cards from other projects but leaves them out of its badge.
it("counts both visible pending cards in the Decisions tab when another project has a decision", () => {
  daemon.state.decisions = [decision("local", 5), { ...decision("elsewhere", 7), projectId: "other" }];
  render(StatusBar);
  render(RightPane);
  render(ReadingRoom);
  const pane = within(screen.getByTestId("right-pane"));
  const room = within(screen.getByTestId("reading-room"));
  expect(pane.getByTestId("decision-elsewhere")).toBeVisible();
  expect(pane.getByTestId("decision-local")).toBeVisible();
  expect(screen.getByTestId("escalation-badge")).toHaveTextContent("2");
  expect(room.getByRole("button", { name: /pending/i })).toHaveTextContent("2");
  expect(pane.getByTestId("right-tab-lawh-count")).toHaveTextContent("2");
});
