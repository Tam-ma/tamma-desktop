import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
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
  ui.closeView();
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
