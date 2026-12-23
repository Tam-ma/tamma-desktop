import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { normalizeRun, requirements } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import RequirementsCard from "./RequirementsCard.svelte";

afterEach(() => {
  cleanup();
  requirements.reset();
  vi.restoreAllMocks();
});

const MIDNIGHT =
  "(2) In London, any booking that crosses midnight is allowed as long as it stays within opening hours, and an end at exactly 00:00 counts as minute 1440 of the start day.";

/** A run waiting for approval: the person answered one question, Tamma made a change. */
function approvalRun() {
  const wait = {
    wait_id: "w-approve",
    stage_id: "approve",
    kind: "plan_decision",
    options: [
      { id: "approve", label: "approve" },
      { id: "change", label: "change" },
    ],
    questions: [],
  };
  const row = {
    run_id: "req-assumed",
    project_id: "repo",
    thread_id: "orc:repo",
    stage: "approve",
    status: "active",
    waiting_for_you: true,
    wait,
  };
  const detail = {
    ...row,
    questions: [
      { id: "q1", text: "Which rooms does this cover?", options: [] },
      { id: "q2", text: "Which midnight-crossing bookings should London allow?", options: [] },
    ],
    answers: [
      { round: 1, answers: [{ question_id: "q1", answer: "Only the London room." }], note: null, by: "person" },
      // Kept before rounds named their author: not known to be the person's.
      { round: 1, answers: [{ question_id: "q1", answer: "Any room." }], note: null },
      { round: 1, answers: [{ question_id: "q2", answer: "Allow them within opening hours." }], note: null, by: "orchestrator" },
    ],
    document: "# Requirements\n\n## Acceptance criteria\n- AC-1: London bookings may cross midnight. [source assumption]\n",
    assumption_reason: null,
    assumptions: [
      { about: "", chose: MIDNIGHT, keeps_existing: false, by: "orchestrator", from: "change" },
      {
        about: "Room list",
        chose: "Keep the room list as it is",
        keeps_existing: true,
        why: "The ticket does not mention it",
        by: "orchestrator",
        from: "assumptions",
      },
      { about: "", chose: "Totals round half up.", by: "tamma", from: "document" },
      {
        about: "Bookings at 00:00",
        chose: "Count 00:00 as minute 1440",
        keeps_existing: false,
        changes: "A booking may end at midnight",
        why: "w",
        by: "orchestrator",
        from: "assumptions",
      },
      { about: "", chose: "", by: "tamma", from: "unreadable" },
    ],
    held_messages: [],
  };
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: DaemonOp };
    if (op.op === "requirements_get") return detail;
    return { runs: [] };
  });
  return row;
}

describe("RequirementsCard: Tamma's assumptions are never the person's answers", () => {
  it("lists Tamma's assumptions in their own section and calls out a change to existing behaviour", async () => {
    render(RequirementsCard, { run: normalizeRun(approvalRun())! });

    const section = await screen.findByTestId("requirements-assumptions");
    expect(section).toHaveTextContent("Tamma's assumptions");
    const items = screen.getAllByTestId("requirements-assumption");
    expect(items.map((i) => i.getAttribute("data-keeps"))).toEqual(["false", "true", "unknown", "false", "unknown"]);
    // An unreadable list still shows, and says why the person approves.
    expect(items[4]).toHaveTextContent("could not be read");
    // The change at approval: named as Tamma's change, with the callout.
    expect(items[0]).toHaveTextContent("A change Tamma made to the requirements");
    expect(items[0]).toHaveTextContent(MIDNIGHT);
    expect(items[0]!.querySelector('[data-testid="requirements-assumption-changes"]')).toHaveTextContent(
      "Changes existing behaviour",
    );
    // A choice that keeps existing behaviour has no callout.
    expect(items[1]!.querySelector('[data-testid="requirements-assumption-changes"]')).toBeNull();
    expect(items[1]!.querySelector('[data-testid="requirements-assumption-unstated"]')).toBeNull();
    // The older one-line shape says nothing either way: it may change existing behaviour.
    expect(items[2]!.querySelector('[data-testid="requirements-assumption-unstated"]')).not.toBeNull();
    expect(items[3]!.querySelector('[data-testid="requirements-assumption-changes"]')).toHaveTextContent(
      "Changes existing behaviour: A booking may end at midnight",
    );
  });

  it("labels only the person's answer as theirs", async () => {
    render(RequirementsCard, { run: normalizeRun(approvalRun())! });

    await screen.findByTestId("requirements-qa-history");
    const answers = screen.getAllByTestId("requirements-qa-answer");
    expect(answers).toHaveLength(3);
    const legacy = answers.find((a) => a.textContent?.includes("Any room."))!;
    expect(legacy).toHaveAttribute("data-by", "tamma");
    expect(legacy.textContent).not.toContain("Your answer");
    const mine = answers.find((a) => a.textContent?.includes("Only the London room."))!;
    const tamma = answers.find((a) => a.textContent?.includes("Allow them within opening hours."))!;
    expect(mine).toHaveAttribute("data-by", "person");
    expect(mine).toHaveTextContent("Your answer");
    expect(tamma).toHaveAttribute("data-by", "tamma");
    expect(tamma).toHaveTextContent("Tamma's assumption (not your answer)");
    expect(tamma.textContent).not.toContain("Your answer");
  });

  it("never leaves out an assumption that holds the approval, and counts those it leaves out", async () => {
    const row = approvalRun();
    const keeps = Array.from({ length: 70 }, (_, i) => ({
      about: `Keep ${i}`,
      chose: `Keep rule ${i} as it is`,
      keeps_existing: true,
      by: "orchestrator",
      from: "assumptions",
    }));
    const holding = [
      { about: "Late 1", chose: "Allow late bookings", keeps_existing: false, by: "orchestrator", from: "assumptions" },
      { about: "Late 2", chose: "Say nothing either way", by: "orchestrator", from: "assumptions" },
      { about: "", chose: "", by: "tamma", from: "unreadable" },
    ];
    const detail = {
      ...row,
      questions: [],
      answers: [],
      document: "# Requirements\n",
      assumption_reason: null,
      assumptions: [...keeps, ...holding],
      held_messages: [],
    };
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: DaemonOp };
      if (op.op === "requirements_get") return detail;
      return { runs: [] };
    });
    render(RequirementsCard, { run: normalizeRun(row)! });

    await screen.findByTestId("requirements-assumptions");
    const items = screen.getAllByTestId("requirements-assumption");
    expect(items).toHaveLength(64);
    const keepsShown = items.filter((i) => i.getAttribute("data-keeps") === "true");
    expect(keepsShown).toHaveLength(61);
    expect(items.filter((i) => i.getAttribute("data-keeps") !== "true")).toHaveLength(3);
    expect(items.some((i) => i.textContent?.includes("Allow late bookings"))).toBe(true);
    expect(items.some((i) => i.textContent?.includes("Say nothing either way"))).toBe(true);
    expect(items.some((i) => i.textContent?.includes("could not be read"))).toBe(true);
    expect(screen.getByTestId("requirements-assumptions-more")).toHaveTextContent(
      "9 more assumptions that keep existing behaviour are not listed.",
    );
  });

  it("lists every assumption that holds the approval even past the list's size", async () => {
    const row = approvalRun();
    const holding = Array.from({ length: 70 }, (_, i) => ({
      about: `Change ${i}`,
      chose: `Change rule ${i}`,
      keeps_existing: false,
      by: "orchestrator",
      from: "assumptions",
    }));
    const detail = {
      ...row,
      questions: [],
      answers: [],
      document: "# Requirements\n",
      assumption_reason: null,
      assumptions: [
        ...holding,
        { about: "Keep", chose: "Keep the rest as it is", keeps_existing: true, by: "orchestrator", from: "assumptions" },
        // Empty, but it holds the approval: still listed.
        { about: "Empty", chose: "", keeps_existing: false, by: "orchestrator", from: "assumptions" },
      ],
      held_messages: [],
    };
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: DaemonOp };
      if (op.op === "requirements_get") return detail;
      return { runs: [] };
    });
    render(RequirementsCard, { run: normalizeRun(row)! });

    await screen.findByTestId("requirements-assumptions");
    const items = screen.getAllByTestId("requirements-assumption");
    expect(items).toHaveLength(71);
    expect(items.every((i) => i.getAttribute("data-keeps") === "false")).toBe(true);
    expect(screen.getByTestId("requirements-assumptions-more")).toHaveTextContent(
      "1 more assumption that keeps existing behaviour is not listed.",
    );
  });
});
