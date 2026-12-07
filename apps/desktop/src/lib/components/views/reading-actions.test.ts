import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it } from "vitest";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import ReadingRoom from "./ReadingRoom.svelte";

beforeEach(() => {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  reversible.clear();
  daemon.state.decisions = ["first", "second"].map((id, at) => ({ id, title: id, projectId: "project",
    at, source: "task", url: "", summary: "", severity: "normal", status: "pending",
    options: [{ id: "accept", label: "Accept", votes: 0 }], myVote: null, lockedOption: null }));
  ui.focusDecision = null;
});
afterEach(() => {
  cleanup();
  reversible.clear();
});

async function selectAction(label: string | RegExp) {
  await userEvent.click(within(screen.getByTestId("decision-first")).getByRole("button", { name: /More actions/ }));
  // The floating menu stays layout-hidden in jsdom; scope the label to its open portal.
  const menu = await screen.findByRole("menu", { hidden: true });
  await userEvent.click(within(menu).getByText(label));
}

it("sorts pinned decisions first, resolves pin/snooze conflicts and restores snoozed cards", async () => {
  render(ReadingRoom);
  const order = () => screen.getAllByRole("article").map(row => row.getAttribute("data-testid"));
  expect(order()).toEqual(["decision-second", "decision-first"]);
  await selectAction("Pin");
  expect(order()).toEqual(["decision-first", "decision-second"]);
  await selectAction(/For 1 hour/);
  await userEvent.click(screen.getByRole("button", { name: "Keep pinned" }));
  expect(screen.getByTestId("pinned-chip")).toBeVisible();
  await selectAction(/For 4 hours/);
  await userEvent.click(screen.getByRole("button", { name: "Unpin and snooze" }));
  expect(order()).toEqual(["decision-second"]);
  expect(screen.getByRole("button", { name: /Pending/ })).toHaveTextContent("2");
  await userEvent.click(screen.getByTestId("snoozed-strip"));
  await selectAction("Unsnooze");
  expect(screen.queryByTestId("snoozed-strip")).toBeNull();
  expect(order()).toEqual(["decision-second", "decision-first"]);
});

it("keeps an archived decision pending and brings it back through the archived list", async () => {
  render(ReadingRoom);
  await selectAction("Archive");
  expect(screen.queryByTestId("decision-first")).toBeNull();
  expect(screen.getByRole("button", { name: /Pending/ })).toHaveTextContent("2");
  await userEvent.click(screen.getByRole("button", { name: /Show archived/ }));
  await selectAction("Unarchive");
  expect(screen.queryByRole("button", { name: /Show archived/ })).toBeNull();
  expect(screen.getByTestId("decision-first")).toBeVisible();
});
