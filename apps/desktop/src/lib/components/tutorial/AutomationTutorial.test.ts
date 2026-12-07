/**
 * The automation tutorial's screens: each needs its own action before the next opens, there is
 * no skip, the lists come from the matrix interface, and the summary matches the chosen level.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { ui } from "../../stores/ui.svelte";
import { tutorialLevelsReply } from "../../../test/fixtures/tutorial-matrix";
import { parseTutorialMatrix, partition } from "../../tutorial/model";
import { AutomationTutorial } from "../../tutorial/tutorial.svelte";
import Tutorial from "./AutomationTutorial.svelte";

const PAUSED = { version: 1, required_version: 1, completed: false, needs_update: false, completed_version: null, completed_at: null, level: null, automation_paused: true, saved_to: "this_computer" };

function fakeDaemon(levels: unknown = tutorialLevelsReply()) {
  const calls: DaemonOp[] = [];
  return {
    calls,
    async call(op: DaemonOp): Promise<unknown> {
      calls.push(op);
      switch (op.op) {
        case "governance_tutorial_status":
          return PAUSED;
        case "governance_tutorial_levels":
          return levels;
        case "governance_tutorial_complete":
          return { value: op.level, status: { ...PAUSED, completed: true, completed_version: 1, completed_at: "2026-12-01T10:05:00.000Z", level: op.level, automation_paused: false } };
        default:
          throw new Error(`unexpected ${op.op}`);
      }
    },
  };
}

async function setup(levels?: unknown) {
  const daemon = fakeDaemon(levels);
  const nav = { view: "orc", openView(v: string) { this.view = v; } };
  const tutorial = new AutomationTutorial(daemon, nav, () => "2026-12-01T10:00:00.000Z");
  await tutorial.refresh();
  tutorial.open();
  render(Tutorial, { props: { tutorial } });
  await waitFor(() => expect(tutorial.matrix).not.toBeNull());
  return { daemon, tutorial };
}

const step = () => Number(screen.getByTestId("automation-tutorial").dataset["screen"]);
const cont = () => screen.getByTestId("tutorial-continue");
const ids = (list: HTMLElement) => within(list).queryAllByRole("listitem").map((li) => li.dataset["action"]).filter(Boolean);

async function advance(): Promise<void> {
  const before = step();
  expect(cont()).toBeEnabled();
  await fireEvent.click(cont());
  await waitFor(() => expect(step()).toBe(before + 1));
}

/** Checks Continue is disabled on this screen, does `act`, then advances. */
async function needs(act: () => Promise<void>): Promise<void> {
  expect(cont()).toBeDisabled();
  await act();
  await advance();
}

describe("AutomationTutorial", () => {
  beforeEach(() => {
    i18n.setLocale("en");
    ui.closeView();
  });
  afterEach(() => cleanup());

  it("has no skip and no accept-all, and each screen needs its own action", async () => {
    const { daemon, tutorial } = await setup();
    const all = document.body.textContent ?? "";
    expect(all).not.toMatch(/\bskip\b|accept all/i);
    expect(screen.queryByRole("button", { name: /skip|accept all|later/i })).toBeNull();

    expect(step()).toBe(1);
    await advance();
    // 2: the tick.
    await needs(async () => { await fireEvent.click(within(screen.getByTestId("tutorial-tick-2")).getByRole("checkbox")); });
    expect(step()).toBe(3);
    expect(ids(screen.getByTestId("tutorial-examples"))).toEqual(["fs.read", "fs.write", "git.commit", "git.push", "forge.pr.merge.default"]);
    await advance();
    // 4: move the slider and watch actions switch.
    const slider = screen.getByTestId("tutorial-slider");
    expect(screen.getByTestId("tutorial-slider-list").querySelector('[data-action="git.push"]')?.getAttribute("data-runs")).toBe("false");
    await needs(async () => { await fireEvent.input(slider, { target: { value: "60" } }); });
    // 5: the tick.
    expect(step()).toBe(5);
    await needs(async () => { await fireEvent.click(within(screen.getByTestId("tutorial-tick-5")).getByRole("checkbox")); });
    // 6.
    expect(screen.getByTestId("tutorial-locked").querySelectorAll("li")).toHaveLength(8);
    // The copy above the list counts the same locked actions.
    expect(screen.getByText(/^Eight actions have fixed levels\./)).toBeTruthy();
    await advance();
    // 7: approve one practice request and decline the other.
    expect(cont()).toBeDisabled();
    await fireEvent.click(within(screen.getByTestId("practice-push")).getByRole("button", { name: /approve/i }));
    expect(cont()).toBeDisabled();
    await needs(async () => { await fireEvent.click(within(screen.getByTestId("practice-command")).getByRole("button", { name: /decline/i })); });
    // 8: open the warning, then close without saving.
    expect(step()).toBe(8);
    await fireEvent.click(screen.getByTestId("tutorial-override-open"));
    const dialog = await screen.findByTestId("tutorial-override-dialog");
    expect(within(dialog).getByRole("button", { name: /save/i })).toBeDisabled();
    expect(cont()).toBeDisabled();
    await needs(async () => {
      await fireEvent.click(within(dialog).getByTestId("tutorial-override-close"));
      await waitFor(() => expect(screen.queryByTestId("tutorial-override-dialog")).toBeNull());
    });
    await advance(); // 9
    await advance(); // 10
    // 11: 75 is preselected.
    expect(step()).toBe(11);
    expect(within(screen.getByTestId("preset-75")).getByRole("radio")).toBeChecked();
    await advance();
    // 12: the tick, then turn on.
    expect(step()).toBe(12);
    const turnOn = screen.getByTestId("tutorial-turn-on");
    expect(turnOn).toBeDisabled();
    await fireEvent.click(within(screen.getByTestId("tutorial-tick-12")).getByRole("checkbox"));
    expect(turnOn).toBeEnabled();
    await fireEvent.click(turnOn);
    await screen.findByTestId("tutorial-done");

    const complete = daemon.calls.find((c) => c.op === "governance_tutorial_complete");
    expect(complete).toEqual({
      op: "governance_tutorial_complete",
      version: 1,
      level: 75,
      ticks: [
        { screen: 2, statement: "ai-mistakes/1", at: "2026-12-01T10:00:00.000Z" },
        { screen: 5, statement: "default-75/1", at: "2026-12-01T10:00:00.000Z" },
        { screen: 12, statement: "turn-on/1", at: "2026-12-01T10:00:00.000Z" },
      ],
    });
    expect(tutorial.paused).toBe(false);
  });

  for (const locale of ["en", "ar"] as const) {
    it(`lists leaving plan mode and an agent's question among the actions that always ask (${locale})`, async () => {
      i18n.setLocale(locale);
      await setup();
      await advance();
      await needs(async () => { await fireEvent.click(within(screen.getByTestId("tutorial-tick-2")).getByRole("checkbox")); });
      await advance();
      await needs(async () => { await fireEvent.input(screen.getByTestId("tutorial-slider"), { target: { value: "60" } }); });
      await fireEvent.click(within(screen.getByTestId("tutorial-tick-5")).getByRole("checkbox"));
      await advance();
      expect(step()).toBe(6);
      const list = screen.getByTestId("tutorial-always-ask");
      const m = parseTutorialMatrix(tutorialLevelsReply());
      const count = m.actions.filter((a) => a.level === m.dial.never).length;
      expect(screen.getByTestId("tutorial-always-ask-toggle").textContent).toContain(String(count));
      const row = (id: string) => list.querySelector(`[data-action="${id}"]`)?.textContent?.trim();
      expect(row("agent.mode.switch")).toBe("The agent enters or leaves plan mode, or switches to another of its modes.");
      expect(row("agent.ask.person")).toBe("The agent asks the person a question and waits for the answer.");
    });
  }

  it("does not open the next screen while an action is missing, even when Continue is pressed", async () => {
    const { tutorial } = await setup();
    await advance();
    expect(step()).toBe(2);
    tutorial.next();
    await fireEvent.click(cont());
    expect(step()).toBe(2);
    expect(screen.getByText(/tick the box to continue/i)).toBeInTheDocument();
  });

  it("renders screen 5's lists from the matrix interface", async () => {
    const levels = tutorialLevelsReply();
    // A matrix where pushing asks at 75 must show it under "still asks".
    const moved = { ...levels, actions: levels.actions.map((a) => (a.id === "git.push" ? { ...a, level: 80 } : a)) };
    const { daemon, tutorial } = await setup(moved);
    expect(daemon.calls.some((c) => c.op === "governance_tutorial_levels")).toBe(true);
    tutorial.index = 4;
    const lists = await screen.findByTestId("tutorial-default-lists");
    const expected = partition(parseTutorialMatrix(moved), 75);
    expect(ids(screen.getByTestId("tutorial-default-lists-runs-list"))).toEqual(expected.runs.map((r) => r.id));
    expect(ids(screen.getByTestId("tutorial-default-lists-asks-list"))).toEqual(expected.asks.map((r) => r.id));
    expect(ids(screen.getByTestId("tutorial-default-lists-asks-list"))).toContain("git.push");
    expect(within(lists).getByText("Runs by itself at 75")).toBeInTheDocument();
    expect(within(lists).getByText("Merging to the main branch")).toBeInTheDocument();
    expect(within(lists).getByText("Deploying to QA")).toBeInTheDocument();
  });

  it("needs two different practice requests on screen 7, and keeps the answers when going back", async () => {
    const { tutorial } = await setup();
    tutorial.index = 6;
    const push = await screen.findByTestId("practice-push");
    await fireEvent.click(within(push).getByRole("button", { name: /approve/i }));
    await fireEvent.click(within(push).getByRole("button", { name: /decline/i }));
    // One card approved then declined is still one card.
    expect(cont()).toBeDisabled();
    await fireEvent.click(within(screen.getByTestId("practice-command")).getByRole("button", { name: /approve/i }));
    expect(cont()).toBeEnabled();
    await fireEvent.click(screen.getByTestId("tutorial-back"));
    await waitFor(() => expect(step()).toBe(6));
    await advance();
    expect(screen.getByTestId("practice-push").dataset["answer"]).toBe("declined");
    expect(screen.getByTestId("practice-command").dataset["answer"]).toBe("approved");
    expect(cont()).toBeEnabled();
  });

  it("starts an update on the person's own level, not the default", async () => {
    const daemon = fakeDaemon();
    const base = daemon.call;
    daemon.call = (async (op: DaemonOp) => (op.op === "governance_tutorial_status" ? { ...PAUSED, needs_update: true, completed_version: 0, level: 40 } : base(op))) as typeof daemon.call;
    const tutorial = new AutomationTutorial(daemon, { view: "orc", openView() {} });
    await tutorial.refresh();
    tutorial.open();
    await waitFor(() => expect(tutorial.matrix).not.toBeNull());
    expect(tutorial.progress.level).toBe(40);
  });

  it("shows the summary for the level chosen on screen 11", async () => {
    const { tutorial } = await setup();
    tutorial.index = 10;
    await fireEvent.click(within(await screen.findByTestId("preset-50")).getByRole("radio"));
    expect(tutorial.progress.level).toBe(50);
    tutorial.index = 11;
    const summary = await screen.findByTestId("tutorial-summary");
    expect(summary.dataset["level"]).toBe("50");
    expect(screen.getByTestId("tutorial-chosen")).toHaveTextContent("You chose 50.");
    const expected = partition(parseTutorialMatrix(tutorialLevelsReply()), 50);
    expect(ids(screen.getByTestId("tutorial-summary-runs-list"))).toEqual(expected.runs.map((r) => r.id));
    expect(ids(screen.getByTestId("tutorial-summary-asks-list"))).toEqual(expected.asks.map((r) => r.id));
    expect(ids(screen.getByTestId("tutorial-summary-asks-list"))).toContain("git.push");
  });

  it("opens read-only for review after it is finished", async () => {
    const daemon = fakeDaemon();
    daemon.call = (async (op: DaemonOp) => {
      daemon.calls.push(op);
      if (op.op === "governance_tutorial_status") return { ...PAUSED, completed: true, automation_paused: false, level: 50, completed_version: 1 };
      if (op.op === "governance_tutorial_levels") return tutorialLevelsReply();
      throw new Error(op.op);
    }) as typeof daemon.call;
    const nav = { view: "orc", openView(v: string) { this.view = v; } };
    const tutorial = new AutomationTutorial(daemon, nav);
    await tutorial.refresh();
    tutorial.open();
    expect(tutorial.mode).toBe("review");
    render(Tutorial, { props: { tutorial } });
    await waitFor(() => expect(tutorial.matrix).not.toBeNull());
    tutorial.index = 1;
    const box = await waitFor(() => within(screen.getByTestId("tutorial-tick-2")).getByRole("checkbox"));
    expect(box).toBeChecked();
    expect(box).toBeDisabled();
    tutorial.index = 11;
    await screen.findByTestId("tutorial-summary");
    expect(screen.queryByTestId("tutorial-turn-on")).toBeNull();
    expect(screen.getByTestId("tutorial-summary").dataset["level"]).toBe("50");
    expect(daemon.calls.some((c) => c.op === "governance_tutorial_complete")).toBe(false);
  });

  it("shows only the changed points as a short update", async () => {
    const daemon = fakeDaemon();
    const base = daemon.call;
    daemon.call = (async (op: DaemonOp) => (op.op === "governance_tutorial_status" ? { ...PAUSED, needs_update: true, completed_version: 0 } : base(op))) as typeof daemon.call;
    const tutorial = new AutomationTutorial(daemon, { view: "orc", openView() {} });
    await tutorial.refresh();
    tutorial.open();
    expect(tutorial.mode).toBe("update");
    expect(tutorial.screens).toEqual([2, 5, 11, 12]);
  });
});
