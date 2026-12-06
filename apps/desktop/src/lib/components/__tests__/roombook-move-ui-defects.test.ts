// Defects from the v0.1.42 roombook-move benchmark run (work-ui …T224850).
import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { OrcItem, SubThread } from "../../ipc/types";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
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
