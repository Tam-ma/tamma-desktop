import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { reversible } from "../../reversible/actions.svelte";
import { ui } from "../../stores/ui.svelte";
import DecisionCard from "./DecisionCard.svelte";

afterEach(() => {
  cleanup();
  reversible.clear();
  ui.closeView();
});
it("reverses the card's archived state and opens lineage and history from its own menu", async () => {
  reversible.clear();
  const decision = normalizeLawhDecision({ decisionId: "gate", wording: { question: "Review the release" } })!;
  render(DecisionCard, { decision });
  const user = userEvent.setup();
  async function choose(name: string) {
    await user.click(screen.getByRole("button", { name: /More actions/ }));
    const menu = await screen.findByRole("menu", { hidden: true });
    await user.click(within(menu).getByText(name));
  }
  await choose("Archive");
  expect(reversible.flagsOf(decision.id).archived).toBe(true);
  await choose("Unarchive");
  expect(reversible.flagsOf(decision.id).archived).toBe(false);
  await choose("Show document lineage");
  expect(ui.view).toBe("lineage");
  await choose("Action history");
  expect(reversible.historyOpen).toBe(true);
});
