import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import { tutorialLevelsReply } from "../../../test/fixtures/tutorial-matrix";
import { i18n } from "../../i18n/i18n.svelte";
import { ui } from "../../stores/ui.svelte";
import { AutomationTutorial } from "../../tutorial/tutorial.svelte";
import Tutorial from "./AutomationTutorial.svelte";

afterEach(() => { cleanup(); ui.closeView(); });

it("marks the saved preset when revisiting the level chooser after completing the tutorial", async () => {
  const tutorial = new AutomationTutorial({ call: async op => {
    if (op.op === "governance_tutorial_status") return { completed: true, level: 50, completed_version: 1, automation_paused: false };
    if (op.op === "governance_tutorial_levels") return tutorialLevelsReply();
    throw new Error("Review should only read tutorial state");
  } }, ui);
  await tutorial.refresh();
  tutorial.open();
  for (let step = 0; step < 10; step++) tutorial.next();
  render(Tutorial, { props: { tutorial } });
  const current = await screen.findByTestId("preset-50");
  expect(current).toHaveTextContent(i18n.t("tutorial.s11.current"));
  expect(within(current).getByRole("radio")).toBeChecked();
  expect(within(current).getByRole("radio")).toBeDisabled();
  expect(screen.getByTestId("preset-75")).not.toHaveTextContent(i18n.t("tutorial.s11.current"));
});
