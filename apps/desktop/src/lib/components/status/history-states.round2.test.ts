import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import { tick } from "svelte";
import { reversible } from "../../reversible/actions.svelte";
import ActionHistoryDrawer from "./ActionHistoryDrawer.svelte";
import UndoChip from "./UndoChip.svelte";

afterEach(() => {
  cleanup();
  reversible.clear();
});
it("shows empty history, then wake time and action cost in the recorded history", async () => {
  reversible.clear();
  reversible.historyOpen = true;
  render(ActionHistoryDrawer);
  expect(await screen.findByTestId("history-empty")).toBeVisible();
  const when = Date.now() + 3600000;
  reversible.perform("snooze", "decision", "Review first", { until: when });
  reversible.perform("settle", "run", "Reviewed run");
  await tick();
  const rows = screen.getAllByTestId("history-row");
  expect(rows[1]).toHaveTextContent(/Review first.*until/i);
  expect(rows[0]).toHaveTextContent(/Reviewed run/);
  render(UndoChip);
  reversible.perform("snooze", "second", "Review later", { until: when });
  await tick();
  expect(screen.getByTestId("undo-chip")).toHaveTextContent(/Review later/i);
  await fireEvent.click(screen.getByTestId("undo-now"));
  expect(reversible.isSnoozed("second", Date.now())).toBe(false);
});
