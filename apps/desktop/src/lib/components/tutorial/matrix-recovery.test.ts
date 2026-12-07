import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tutorialLevelsReply } from "../../../test/fixtures/tutorial-matrix";
import { i18n } from "../../i18n/i18n.svelte";
import { ui } from "../../stores/ui.svelte";
import { AutomationTutorial } from "../../tutorial/tutorial.svelte";
import Tutorial from "./AutomationTutorial.svelte";

afterEach(() => { cleanup(); ui.closeView(); });

it("keeps the matrix step locked on failure and shows the retried matrix", async () => {
  const matrix = tutorialLevelsReply();
  matrix.actions = matrix.actions.filter(action => action.id === "git.push");
  const call = vi.fn().mockRejectedValueOnce("Matrix is offline").mockResolvedValueOnce(matrix);
  const tutorial = new AutomationTutorial({ call }, ui);
  tutorial.index = 2;
  render(Tutorial, { props: { tutorial } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Matrix is offline");
  expect(screen.getByTestId("tutorial-continue")).toBeDisabled();
  await fireEvent.click(screen.getByRole("button", { name: i18n.t("tutorial.retry") }));
  const examples = await screen.findByTestId("tutorial-examples");
  expect(within(examples).getAllByRole("listitem").map(row => row.dataset["action"])).toEqual(["git.push"]);
  expect(screen.getByTestId("tutorial-continue")).toBeEnabled();
});

it.each([["fs.read", "asks"], ["forge.pr.merge.default", "runs"]])(
  "renders an explicit empty %s counterpart in the level summary", async (id, empty) => {
    const matrix = tutorialLevelsReply();
    matrix.actions = matrix.actions.filter(action => action.id === id);
    const tutorial = new AutomationTutorial({ call: async () => matrix }, ui);
    tutorial.index = 11;
    render(Tutorial, { props: { tutorial } });
    const list = await screen.findByTestId("tutorial-summary-" + empty + "-list");
    expect(within(list).getByRole("listitem")).toHaveTextContent(i18n.t("tutorial.none"));
    expect(screen.getByTestId("tutorial-summary").querySelector("[data-action]")).toHaveAttribute("data-action", id);
  },
);

it("keeps confirmation available after a failed save and returns to chat after an account save", async () => {
  const call = vi.fn().mockResolvedValueOnce(tutorialLevelsReply()).mockRejectedValueOnce(new Error("Save unavailable"))
    .mockResolvedValueOnce({ status: { completed: true, level: 50, automation_paused: false, saved_to: "account" } });
  const tutorial = new AutomationTutorial({ call, readAutonomy: async () => { throw new Error("read offline"); } }, ui);
  ui.view = "tutorial";
  tutorial.index = 11;
  tutorial.choose(50);
  for (const step of [2, 5, 12] as const) tutorial.tick(step, true);
  render(Tutorial, { props: { tutorial } });
  await screen.findByTestId("tutorial-summary");
  await fireEvent.click(screen.getByTestId("tutorial-turn-on"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Save unavailable");
  expect(screen.queryByTestId("tutorial-done")).toBeNull();
  await fireEvent.click(screen.getByTestId("tutorial-turn-on"));
  const done = await screen.findByTestId("tutorial-done");
  expect(done).toHaveTextContent(i18n.t("tutorial.done.saved.account"));
  expect(tutorial.status?.level).toBe(50);
  await fireEvent.click(within(done).getByRole("button"));
  expect(ui.view).toBe("orc");
});
