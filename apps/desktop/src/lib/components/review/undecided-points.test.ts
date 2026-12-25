import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import UndecidedPoints from "./UndecidedPoints.svelte";

beforeEach(() => i18n.setLocale("en"));
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("lists every point with both readings and what became of it", async () => {
  const outcomes: [Record<string, string>, string][] = [
    [{ state: "open" }, "Not decided yet."],
    [{ state: "listed" }, "Not asked: no example"],
    [{ state: "kept", decided_by: "person" }, "You kept what was built."],
    [{ state: "kept", decided_by: "tamma" }, "Tamma kept what was built"],
    [{ state: "changed", answer: "it is saved", decided_by: "person" }, "You chose: it is saved"],
    [{ state: "dropped", reason: "decided", evidence: "past meetings are refused" }, "in these words: past meetings are refused"],
    [{ state: "dropped", reason: "project", evidence: "src/a.js:12" }, "the project already did it this way at src/a.js:12"],
    [{ state: "dropped", reason: "unobservable", evidence: "only a name" }, "nobody can see the difference. only a name"],
    [{ state: "dropped", reason: "gone", evidence: "the check was removed" }, "a fix took it out of the change. the check was removed"],
  ];
  const undecided = outcomes.map(([outcome], i) => ({
    questionId: `p${i}`,
    question: `Case ${i}`,
    built: `built ${i}`,
    other: `other ${i}`,
    ...outcome,
  }));
  const call = vi.spyOn(daemon, "call").mockResolvedValue({ undecided: [...undecided, null, { question: "no id" }] });
  render(UndecidedPoints, { workflowId: "w" });
  expect(await screen.findByTestId("undecided-points")).toHaveTextContent(`(${outcomes.length})`);
  outcomes.forEach(([, text], i) => {
    const row = screen.getByTestId(`undecided-point-p${i}`);
    for (const part of [`Case ${i}`, `built ${i}`, `other ${i}`, text]) expect(row).toHaveTextContent(part);
  });
  expect(call).toHaveBeenCalledExactlyOnceWith({ op: "workflow_status", workflow_id: "w" });
});

it.each([{}, { undecided: [] }, null])("shows nothing for a run without points (%j)", async (status) => {
  const call = vi.spyOn(daemon, "call").mockResolvedValue(status);
  render(UndecidedPoints, { workflowId: "w" });
  await vi.waitFor(() => expect(call).toHaveBeenCalled());
  await Promise.resolve();
  expect(screen.queryByTestId("undecided-points")).toBeNull();
});
