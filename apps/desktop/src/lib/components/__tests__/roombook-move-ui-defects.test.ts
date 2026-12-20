// Defects from the v0.1.42 roombook-move benchmark run (work-ui …T224850).
import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { OrcItem, SubThread } from "../../ipc/types";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { handleEffect } from "../../app-effects";
import OrcRow from "../canvas/OrcRow.svelte";
import SubThreadView from "../dock/SubThreadView.svelte";
import RightPane from "../right/RightPane.svelte";

function decision(id: string, at: number) {
  return normalizeLawhDecision({ decisionId: id, projectId: "project", wording: { title: id } }, undefined, at)!;
}
function reviewRow(id: string): OrcItem {
  return { kind: "decision", id: `dc-${id}`, decisionId: id, title: id, severity: "normal", at: 1 };
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.approvals = [];
  daemon.connection.native = false;
  daemon.connection.phase = "idle";
  ui.setRightTab("lawh");
  ui.focusDecision = null;
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("scrolls the Decisions pane to the card that \"Review and decide\" names", async () => {
  daemon.state.decisions = [decision("clarify", 5), decision("open-points", 7), decision("plan-answer", 9)];
  render(RightPane);
  render(OrcRow, { props: { item: reviewRow("plan-answer") } });
  const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");

  await fireEvent.click(screen.getByTestId("orc-row-review"));
  await tick();

  const card = within(screen.getByTestId("right-pane")).getByTestId("decision-plan-answer");
  expect(scrolled.mock.contexts).toContain(card.parentElement);
});

it("scrolls to the same card again when the person asks for it a second time", async () => {
  daemon.state.decisions = [decision("clarify", 5), decision("plan-answer", 9)];
  render(RightPane);
  render(OrcRow, { props: { item: reviewRow("plan-answer") } });
  const review = screen.getByTestId("orc-row-review");
  await fireEvent.click(review);
  await tick();
  const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");

  await fireEvent.click(review);
  await tick();

  const card = within(screen.getByTestId("right-pane")).getByTestId("decision-plan-answer");
  expect(scrolled.mock.contexts).toContain(card.parentElement);
});

it("shows a sub-agent's finished turn when its view mounts again (the maximised panel)", async () => {
  vi.useFakeTimers();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  const planner: SubThread = { id: "plan", agent: "planner", title: "Plan", status: "waiting", projectId: "repo", lines: [] };
  vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list")
      return {
        turns: [
          { status: "completed", turn_id: "older", sub_thread_id: "plan", project_id: "repo", started_at_ms: 1 },
          { status: "completed", turn_id: "latest", sub_thread_id: "plan", project_id: "repo", started_at_ms: 2 },
        ],
      };
    const text = op.op === "provider_turn_events" && op.turn_id === "latest" ? "Two decisions are still needed" : "stale";
    return { events: [{ event: { type: "text_delta", text } }], next_after_seq: 2 };
  });

  render(SubThreadView, { sub: planner });
  await vi.advanceTimersByTimeAsync(0);

  expect(screen.getByText("Two decisions are still needed")).toBeVisible();
  expect(screen.queryByText("stale")).toBeNull();
});

it("scrolls again when a deep link names the same decision twice", async () => {
  daemon.state.decisions = [decision("clarify", 5), decision("plan-answer", 9)];
  render(RightPane);
  handleEffect({ type: "route", route: { route: "decision", decisionId: "plan-answer" }, requiresConfirmation: false }, daemon, ui);
  await tick();
  const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");

  handleEffect({ type: "route", route: { route: "decision", decisionId: "plan-answer" }, requiresConfirmation: false }, daemon, ui);
  await tick();

  const card = within(screen.getByTestId("right-pane")).getByTestId("decision-plan-answer");
  expect(scrolled.mock.contexts).toContain(card.parentElement);
});

it("scrolls to a requested card once it renders after the request", async () => {
  daemon.state.decisions = [decision("clarify", 5)];
  render(RightPane);
  const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");
  ui.openDecision("late");
  await tick();
  expect(scrolled).not.toHaveBeenCalled();

  daemon.state.decisions = [decision("clarify", 5), decision("late", 9)];
  await tick();

  const card = within(screen.getByTestId("right-pane")).getByTestId("decision-late");
  expect(scrolled.mock.contexts).toEqual([card.parentElement]);
});

type Turn = { status: string; turn_id: string; sub_thread_id: string; project_id: string; started_at_ms: number };
function liveDaemon(turns: () => Turn[], text: (turnId: string) => string, status = "completed") {
  vi.useFakeTimers();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  return vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list") return { turns: turns() };
    const id = op.op === "provider_turn_events" ? op.turn_id : "";
    return { status, events: [{ event: { type: "text_delta", text: text(id) } }], next_after_seq: 2, has_more: false };
  });
}
function planner(status: SubThread["status"]): SubThread {
  return { id: "plan", agent: "planner", title: "Plan", status, projectId: "repo", lines: [] };
}

it("shows only this sub-agent's newest turn when other children and projects have newer ones", async () => {
  liveDaemon(
    () => [
      { status: "completed", turn_id: "mine-old", sub_thread_id: "plan", project_id: "repo", started_at_ms: 1 },
      { status: "completed", turn_id: "mine", sub_thread_id: "plan", project_id: "repo", started_at_ms: 2 },
      { status: "running", turn_id: "sibling", sub_thread_id: "test", project_id: "repo", started_at_ms: 3 },
      { status: "running", turn_id: "elsewhere", sub_thread_id: "plan", project_id: "other", started_at_ms: 4 },
    ],
    (id) => `output of ${id}`,
  );

  render(SubThreadView, { sub: planner("waiting") });
  await vi.advanceTimersByTimeAsync(0);

  expect(screen.getByText("output of mine")).toBeVisible();
  for (const other of ["mine-old", "sibling", "elsewhere"]) expect(screen.queryByText(`output of ${other}`)).toBeNull();
});

it("reads a finished turn once, then only re-lists turns to notice a new one", async () => {
  const call = liveDaemon(
    () => [{ status: "completed", turn_id: "mine", sub_thread_id: "plan", project_id: "repo", started_at_ms: 1 }],
    () => "Two decisions are still needed",
  );

  render(SubThreadView, { sub: planner("waiting") });
  await vi.advanceTimersByTimeAsync(2000);

  const ops = call.mock.calls.map(([op]) => op.op);
  expect(ops.filter((op) => op === "provider_turn_events")).toHaveLength(1);
  expect(ops.filter((op) => op === "provider_turn_list").length).toBeGreaterThan(1);
  expect(screen.getByText("Two decisions are still needed")).toBeVisible();
});

it("shows a done sub-agent's output while the daemon still holds its turn, then stops polling", async () => {
  const call = liveDaemon(
    () => [{ status: "completed", turn_id: "mine", sub_thread_id: "plan", project_id: "repo", started_at_ms: 1 }],
    () => "The plan has four tasks",
  );

  render(SubThreadView, { sub: planner("done") });
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByText("The plan has four tasks")).toBeVisible();
  const made = call.mock.calls.length;

  await vi.advanceTimersByTimeAsync(2000);
  expect(call.mock.calls).toHaveLength(made);
});

it("says no streamed output was recorded for a finished sub-agent that has no stored turn", async () => {
  const call = liveDaemon(() => [{ status: "running", turn_id: "sibling", sub_thread_id: "test", project_id: "repo", started_at_ms: 5 }], () => "not mine");

  render(SubThreadView, { sub: planner("done") });
  await vi.advanceTimersByTimeAsync(0);

  expect(screen.getByTestId("subthread-output-gone")).toHaveTextContent("No streamed output was recorded for this step.");
  expect(screen.queryByText("not mine")).toBeNull();
  expect(call.mock.calls.some(([op]) => op.op === "provider_turn_events")).toBe(false);
});

it("shows a waiting notice instead of output-gone when a waiting sub-agent has not started its turn yet", async () => {
  liveDaemon(() => [], () => "");

  render(SubThreadView, { sub: planner("waiting") });
  await vi.advanceTimersByTimeAsync(0);

  expect(screen.getByTestId("subthread-waiting-start")).toHaveTextContent("Waiting for your reply before starting.");
  expect(screen.queryByTestId("subthread-output-gone")).toBeNull();
});

it("does not call a running sub-agent's output gone before its first turn starts", async () => {
  liveDaemon(() => [], () => "");

  render(SubThreadView, { sub: planner("running") });
  await vi.advanceTimersByTimeAsync(0);

  expect(screen.queryByTestId("subthread-output-gone")).toBeNull();
});
