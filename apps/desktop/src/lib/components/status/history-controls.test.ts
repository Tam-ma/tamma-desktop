import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { reversible } from "../../reversible/actions.svelte";
import ActionHistoryDrawer from "./ActionHistoryDrawer.svelte";
import UndoChip from "./UndoChip.svelte";

beforeEach(() => reversible.clear());
afterEach(() => {
  cleanup();
  reversible.clear();
});

it("dismisses the immediate undo, then restores the decision from history", async () => {
  reversible.perform("archive", "card", "Review plan");
  render(UndoChip);
  await fireEvent.click(screen.getByTestId("undo-dismiss"));
  expect(screen.queryByTestId("undo-chip")).toBeNull();
  expect(reversible.flagsOf("card").archived).toBe(true);
  reversible.historyOpen = true;
  render(ActionHistoryDrawer);
  const row = within(await screen.findByTestId("history-row"));
  expect(row.getByText(/Review plan/)).toBeVisible();
  await fireEvent.click(row.getByRole("button"));
  expect(reversible.flagsOf("card").archived).toBe(false);
  expect(row.queryByRole("button")).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(reversible.historyOpen).toBe(false);
});

it("keeps the undo available while focused and reverses the pin", async () => {
  render(UndoChip);
  reversible.perform("pin", "card", "Plan");
  await tick();
  const undo = screen.getByTestId("undo-now");
  await fireEvent.focusIn(undo);
  expect(screen.getByTestId("undo-chip")).toHaveAttribute("data-paused");
  await fireEvent.focusOut(undo);
  expect(screen.getByTestId("undo-chip")).not.toHaveAttribute("data-paused");
  await fireEvent.click(undo);
  expect(reversible.flagsOf("card").pinned).toBe(false);
});
