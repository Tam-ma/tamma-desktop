/**
 * Benchmark defect (roombook-move): the "Not done: tasks, ask_completed" card named its checks
 * by id and its Details showed only the question's and the run's ids, so nothing told the person
 * which plan task, request or criterion was still open. The card now names each check plainly
 * and lists the open work by name: task titles, the words of each request, and each criterion
 * with its wording.
 */
import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { RunCompletionItem, StoredEvent } from "../../ipc/types";
import { lawhAccess } from "../../lawh/access.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, plainDecisionSummary, plainDecisionTitle } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import {
  notDoneCheckLabel,
  openItemText,
  plainNotDoneSummary,
  plainNotDoneTitle,
  readNotDoneOpenWork,
} from "../../workflows/not-done";
import OrcRow from "../canvas/OrcRow.svelte";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";

const TITLE = "Not done: tasks, ask_completed, acceptance";
const SUMMARY = [
  `${TITLE}. Fix the failing checks and check again, or stop the run.`,
  "tasks: Plan tasks not finished: P2 Backoff.",
  "ask_completed: Still requested: validate perPage",
  "acceptance: No passing test or recorded manual check for AC-2. If you checked AC-2 by hand, name it in your reply to record the manual check.",
].join("\n");
const SUBJECT = {
  kind: "not_done",
  failed_checks: ["tasks", "ask_completed", "acceptance"],
  needs_confirmation: false,
  confirm_completion: false,
};
const OPEN = {
  tasks: ["P2 Backoff", " "],
  ask_completed: ["validate perPage"],
  acceptance: ["AC-2: Admins receive the file by mail"],
};

let seq = 0;
function storedEv(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `ev-not-done-${seq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-12-05T00:00:00Z",
    correlation_id: `corr-${seq}`,
    payload,
    tags: [],
  };
}

function publish(): void {
  applyStoredEvents(
    daemon.state,
    [
      storedEv("LAWH.DECISION.PUBLISHED", {
        decisionId: "task-af49f523c5f078707db6242eb37f8166",
        projectId: "roombook",
        workflowId: "wf-01a248ce-e60e-7012-a837-f8d1cf5d94f4",
        title: TITLE,
        summary: TITLE,
        severity: "always_escalate",
        source: "task",
        taskKind: "escalation",
        escalated: true,
        revision: 1,
        subject: SUBJECT,
        options: [
          { id: "request_revision", label: "Check again", votes: 0, recommended: true },
          { id: "reject", label: "Stop run", votes: 0, recommended: false },
        ],
      }),
    ],
    false,
    [],
  );
}

async function loadInbox(subject: Record<string, unknown>, title = TITLE, summary = SUMMARY): Promise<void> {
  vi.spyOn(daemon, "request").mockResolvedValue({
    tasks: [
      {
        task_id: "task-af49f523c5f078707db6242eb37f8166",
        kind: "escalation",
        state: "pending",
        workflow_id: "wf-01a248ce-e60e-7012-a837-f8d1cf5d94f4",
        project_id: "roombook",
        title,
        summary,
        reason: title,
        severity: "always_escalate",
        revision: 1,
        subject,
        options: [
          { id: "request_revision", label: "Check again", recommended: true },
          { id: "reject", label: "Stop run" },
        ],
        created_at: "2026-12-05T00:00:00Z",
      },
    ],
  } as never);
  await daemon.refreshTasks();
}

const card = () => daemon.state.decisions.find((d) => d.id.startsWith("task-af49"))!;

beforeEach(() => {
  seq = 0;
  Object.assign(daemon.state, initialDaemonState());
  i18n.setLocale("en");
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setExperimental([]);
  i18n.setLocale("en");
});

describe("the not-done card names its open work", () => {
  it("lists each failing check's tasks, requests and criteria by name under Details, never an id", async () => {
    publish();
    await loadInbox({ ...SUBJECT, open: OPEN });
    const { container } = render(DecisionCard, { props: { decision: card() } });

    expect(screen.getByRole("heading", { level: 3 })).toHaveTextContent(
      "Not done: Plan tasks · Your requests · Acceptance criteria",
    );
    const open = screen.getByTestId("decision-not-done-open");
    expect(screen.getByTestId("decision-details")).toHaveAttribute("open");
    const checks = within(open).getAllByTestId("decision-not-done-check");
    expect(checks.map((c) => within(c).getAllByText(/.+/)[0]!.textContent)).toEqual([
      "Plan tasks",
      "Your requests",
      "Acceptance criteria",
    ]);
    expect(within(checks[0]!).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "P2 Backoff",
      "An item with no description",
    ]);
    expect(within(checks[1]!).getByRole("listitem")).toHaveTextContent("validate perPage");
    expect(within(checks[2]!).getByRole("listitem")).toHaveTextContent("AC-2: Admins receive the file by mail");

    // The summary names each check plainly too.
    const summary = screen.getByTestId("decision-escalation-summary").textContent ?? "";
    expect(summary).toContain("Plan tasks: Plan tasks not finished: P2 Backoff.");
    expect(summary).toContain("Your requests: Still requested: validate perPage");
    expect(summary.startsWith("Not done: Plan tasks · Your requests · Acceptance criteria. Fix")).toBe(true);

    const text = container.textContent ?? "";
    expect(text).not.toMatch(/task-af49|wf-01a2|ask_completed|^(tasks|acceptance):/m);
    expect(screen.queryByTestId("decision-escalation-reason")).toBeNull();
  });

  it("uses the inbox failure list for an identifier-shaped request, including the escalation reason", async () => {
    const title = "Not done: publish_changelog";
    await loadInbox({ kind: "not_done", failed_checks: ["ask_completed"] }, title,
      title + ". Fix the failing checks.\nask_completed: Still missing.");
    const { container } = render(DecisionCard, { decision: card() });
    expect(container).toHaveTextContent(title);
    expect(container).toHaveTextContent("Your requests: Still missing.");
    expect(container.textContent).not.toMatch(/ask_completed|Another check/);
  });

  it("shows no ids before the task inbox names the open work", () => {
    publish();
    const { container } = render(DecisionCard, { props: { decision: card() } });
    expect(screen.queryByTestId("decision-details")).toBeNull();
    expect(container.textContent).not.toMatch(/task-af49|wf-01a2|ask_completed/);
    expect(screen.getByRole("heading", { level: 3 })).toHaveTextContent("Not done: Plan tasks · Your requests");
  });

  it("names a failing check with nothing to list", async () => {
    publish();
    await loadInbox({ ...SUBJECT, failed_checks: ["tests_on_base", "tasks"], open: { tasks: ["P1 Move booking"] } });
    expect(card().notDoneOpen).toEqual([
      { check: "tests_on_base", items: [] },
      { check: "tasks", items: ["P1 Move booking"] },
    ]);
    render(DecisionCard, { props: { decision: card() } });
    const checks = screen.getAllByTestId("decision-not-done-check");
    expect(checks[0]).toHaveTextContent("Tests on the merged code");
    expect(within(checks[0]!).queryByRole("list")).toBeNull();
  });

  it("keeps the open work when the card's event arrives again, and takes the inbox's latest on a refresh", async () => {
    publish();
    await loadInbox({ ...SUBJECT, open: OPEN });
    // The event never carries the open work; arriving again, it leaves the inbox's list alone.
    publish();
    expect(card().notDoneOpen?.map((w) => w.items)).toEqual([["P2 Backoff", ""], ["validate perPage"], ["AC-2: Admins receive the file by mail"]]);
    // A later inbox read (after a repair round) replaces it.
    await loadInbox({ ...SUBJECT, failed_checks: ["acceptance"], open: { acceptance: ["AC-2: Admins receive the file by mail"] } });
    expect(card().notDoneOpen).toEqual([{ check: "acceptance", items: ["AC-2: Admins receive the file by mail"] }]);
  });
});

describe("not-done wording", () => {
  it("labels unknown generated reasons and preserves unrelated prose", () => {
    expect(plainNotDoneSummary(
      "Not done: future_check, ask_completed. Fix the failing checks.\nfuture_check: No evidence.\nask_completed: Still open.\nnote: future_check is an example.",
      ["future_check", "ask_completed"],
    )).toBe("Not done: Another check · Your requests. Fix the failing checks.\nAnother check: No evidence.\nYour requests: Still open.\nnote: future_check is an example.");
    expect(plainNotDoneSummary("Not done: Add the export button.\nask_completed: Still open.", ["ask_completed"])).toBe(
      "Not done: Add the export button.\nYour requests: Still open.",
    );
    expect(plainNotDoneSummary("Example\nfuture_check: keep this", [])).toBe("Example\nfuture_check: keep this");
  });

  it("maps every check id to a plain name, and an unknown one to Another check", () => {
    for (const id of ["end_state", "tasks", "review", "tests_on_base", "tests_on_head", "landed", "nothing_waiting",
      "ask_completed", "visual_verify", "tests_kept", "test_count", "acceptance", "exact_strings", "run_command", "decision_gate",
      "base_current", "premerge", "branch_pushed"]) {
      expect(notDoneCheckLabel(id)).not.toMatch(/_|Another check/);
    }
    expect(notDoneCheckLabel("brand_new_check")).toBe("Another check");
    expect(notDoneCheckLabel("constructor")).toBe("Another check");
  });

  it("rewrites only titles that name checks, and is stable when applied again", () => {
    expect(plainNotDoneTitle("Not done: tasks (the same work is still open after the last repair round)")).toBe(
      "Not done: Plan tasks (the same work is still open after the last repair round)",
    );
    expect(plainNotDoneTitle("Not done: completion was not verified")).toBe("Not done: completion was not verified");
    expect(plainNotDoneTitle("Merge the reviewed change into main?")).toBe("Merge the reviewed change into main?");
    const once = plainDecisionTitle("Not done: review", { notDoneChecks: ["review"] });
    expect(once).toBe("Not done: Review");
    expect(plainDecisionTitle(once)).toBe(once);
    expect(plainNotDoneSummary("Not done: completion was not verified. Fix the failing checks.", [])).toBe(
      "Not done: completion was not verified. Fix the failing checks.",
    );
    expect(plainDecisionSummary("Not done: tasks. Check again re-runs the check.\nnote: kept", { notDoneChecks: ["tasks"] })).toBe(
      "Not done: Plan tasks. Check again re-runs the check.\nnote: kept",
    );
  });

  it("reads the open work defensively", () => {
    expect(readNotDoneOpenWork({ failed_checks: ["tasks", 3, "Bad Id"], open: { tasks: ["A", 1], acceptance: "x" } })).toEqual([
      { check: "tasks", items: ["A"] },
      { check: "acceptance", items: [] },
    ]);
    expect(readNotDoneOpenWork({ open: ["tasks"] })).toEqual([]);
    expect(openItemText("")).toBe("An item with no description");
  });

  it("speaks Arabic", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    expect(plainNotDoneTitle("Not done: tasks, ask_completed")).toBe("لم يكتمل: مهام الخطة · طلباتك");
    expect(openItemText("")).toBe("عنصر بلا وصف");
  });
});

describe("the completion card names the plan tasks still open", () => {
  function completion(checks: RunCompletionItem["checks"]): RunCompletionItem {
    return { kind: "completion", id: "completion", at: 1, projectId: "roombook", workflowId: "wf-1",
      verdict: "not_finished", checks, askedItems: [], summary: "The tests failed on the merged code.", nextStep: null };
  }

  it("lists them by name from the completion event", () => {
    applyStoredEvents(daemon.state, [
      storedEv("WORKFLOW.COMPLETION.CHECKED", {
        workflow_id: "wf-1",
        project_id: "roombook",
        verdict: "not_finished",
        checks: [
          { id: "tests_on_base", ok: false, reason: "The tests failed on the merged code." },
          { id: "tasks", ok: false, reason: "Plan tasks not finished: P1 Move booking; P2 Report.", open: ["P1 Move booking", "P2 Report", ""] },
        ],
        asked_items: [],
        missing_items: [],
        summary: "The tests failed on the merged code.",
      }),
    ], false, []);
    const row = daemon.state.threads["roombook"]!.find((r) => r.kind === "completion") as RunCompletionItem;
    expect(row.checks[1]!.open).toEqual(["P1 Move booking", "P2 Report"]);
    expect(row.checks[0]).not.toHaveProperty("open");
    render(RunCompletionCard, { props: { completion: row } });
    expect(screen.getByTestId("completion-open-tasks")).toHaveTextContent("Plan tasks still open: P1 Move booking · P2 Report");
  });

  it("says nothing more once the tasks check passes", () => {
    render(RunCompletionCard, { props: { completion: completion([{ id: "tasks", ok: true, reason: "", open: ["P1"] }]) } });
    expect(screen.queryByTestId("completion-open-tasks")).toBeNull();
  });
});

describe("Accept as is on not-done cards", () => {
  function publishOverride() {
    applyStoredEvents(
      daemon.state,
      [
        storedEv("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-override-1",
          projectId: "roombook",
          workflowId: "wf-override-1",
          title: "Not done: exact_strings",
          summary: "Not done: exact_strings. Choose Check again to add a note with what to change, Accept as is to continue anyway, or Stop run.",
          severity: "always_escalate",
          source: "task",
          taskKind: "escalation",
          escalated: true,
          revision: 1,
          subject: {
            kind: "not_done",
            failed_checks: ["exact_strings"],
            needs_confirmation: false,
            confirm_completion: false,
            accept_as_is: true,
            retry_recommended: false,
          },
          options: [
            { id: "request_revision", label: "Check again", votes: 0, recommended: false },
            { id: "accept", label: "Accept as is", votes: 0, recommended: false },
            { id: "reject", label: "Stop run", votes: 0, recommended: false },
          ],
        }),
      ],
      false,
      [],
    );
    return daemon.state.decisions.find((d) => d.id === "task-override-1")!;
  }

  function renderInlineOverride() {
    lawhAccess.enabled = false;
    const decision = publishOverride();
    const item = daemon.state.threads["roombook"]!.find((row) => row.kind === "decision")!;
    render(OrcRow, { item });
    return decision;
  }

  it("sends the acknowledged inline override to task.respond on the first press and locks the card", async () => {
    const decision = renderInlineOverride();
    const request = vi.spyOn(daemon, "request").mockResolvedValue({
      task: { task_id: decision.id, kind: "escalation", state: "resolved", revision: 2, response: { decision: "accept" } },
      resumed: true,
    });
    const accept = screen.getByRole("button", { name: "Accept as is" });
    expect(accept).toBeDisabled();
    await fireEvent.click(screen.getByRole("checkbox", { name: /I understand/ }));
    expect(accept).toBeEnabled();
    expect(request).not.toHaveBeenCalled();
    await fireEvent.click(accept);
    expect(request).toHaveBeenCalledExactlyOnceWith("daemon_call", {
      op: { op: "task_respond", task_id: decision.id, expected_revision: 1, response: "accept" },
    });
    expect(await screen.findByTestId("decision-locked-option")).toHaveTextContent("Accept as is");
    expect(daemon.pendingDecisions).toHaveLength(0);
  });

  it("shows the conflict when another answer locked the card before the override arrived", async () => {
    const decision = renderInlineOverride();
    vi.spyOn(daemon, "request")
      .mockRejectedValueOnce({ code: "DAEMON.CONFLICT", message: "Already answered" })
      .mockResolvedValueOnce({
        tasks: [{ task_id: decision.id, kind: "escalation", state: "resolved", revision: 2, response: { decision: "reject" } }],
      });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Accept as is" }));
    expect(await screen.findByTestId("decision-locked-option")).toHaveTextContent("Stop run");
    expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("decision.conflict"));
  });

  it("shows the warning before acknowledgement and keeps the override note separate from Check again", async () => {
    const decision = publishOverride();
    expect(decision.notDoneAcceptAsIs).toBe(true);
    expect(decision.options.map((o) => o.label)).toEqual(["Check again", "Accept as is", "Stop run"]);

    const answerSpy = vi.spyOn(daemon, "answerDecision").mockResolvedValue({
      state: "committed",
      settled: true,
    });
    const view = render(DecisionCard, { props: { decision } });
    const accept = screen.getByRole("button", { name: "Accept as is" });
    expect(accept).not.toHaveClass("btn-primary");
    expect(screen.getByTestId("decision-not-done-override-warning")).toBeVisible();
    const note = screen.getByRole("textbox", { name: /recorded with your override/ });
    await fireEvent.input(note, { target: { value: "  All 80 tests already cover the behavior.  " } });
    await fireEvent.click(screen.getByRole("checkbox"));
    await view.rerender({ decision: { ...decision, summary: "The test's input also contains the formula." } });
    expect(screen.getByRole("checkbox")).toBeChecked();
    await fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    expect(screen.getByTestId("decision-feedback")).toHaveValue("");
    await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Abandoned revision" } });
    expect(answerSpy).not.toHaveBeenCalled();
    await fireEvent.click(accept);
    expect(answerSpy).toHaveBeenCalledExactlyOnceWith("task-override-1", "accept", {
      notes: "All 80 tests already cover the behavior.",
    });
  });

  it("shows a refused override at the actions and keeps the note for retry", async () => {
    const decision = publishOverride();
    const reason = "Only a person can accept a not-done run as is.";
    const request = vi.spyOn(daemon, "request").mockRejectedValueOnce({ code: "DAEMON.RPC_ERROR", message: reason });
    render(DecisionCard, { decision });
    const note = screen.getByRole("textbox", { name: /recorded with your override/ });
    await fireEvent.input(note, { target: { value: "Checked both sort directions." } });
    await fireEvent.click(screen.getByRole("checkbox"));
    const accept = screen.getByRole("button", { name: "Accept as is" });
    await fireEvent.click(accept);
    expect(request).toHaveBeenCalledExactlyOnceWith("daemon_call", {
      op: { op: "task_respond", task_id: decision.id, expected_revision: 1, response: "accept", feedback: "Checked both sort directions." },
    });
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(reason);
    expect(alert.closest("footer")).toBe(accept.closest("footer"));
    expect(note).toHaveValue("Checked both sort directions.");
    expect(accept).toBeEnabled();
    expect(daemon.pendingDecisions).toHaveLength(1);
  });

  it("blocks repeat submissions in flight and reports a reply that leaves the task pending", async () => {
    const decision = publishOverride();
    let finish!: (reply: unknown) => void;
    const request = vi.spyOn(daemon, "request").mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    render(DecisionCard, { decision });
    await fireEvent.click(screen.getByRole("checkbox"));
    const accept = screen.getByRole("button", { name: "Accept as is" });
    await fireEvent.click(accept);
    expect(accept).toBeDisabled();
    await fireEvent.click(accept);
    expect(request).toHaveBeenCalledTimes(1);
    finish({ task: { task_id: decision.id, kind: "escalation", state: "pending", revision: 1 } });
    expect(await screen.findByRole("alert")).toHaveTextContent("Not recorded");
    expect(accept).toBeEnabled();
  });

  it("clears acknowledgement and the optional note for a new task revision", async () => {
    const decision = publishOverride();
    const view = render(DecisionCard, { decision });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.input(screen.getByRole("textbox"), { target: { value: "Only for this revision." } });
    await view.rerender({ decision: { ...decision, taskRevision: 2 } });
    expect(screen.getByRole("checkbox")).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Accept as is" })).toBeDisabled();
    expect(screen.getByRole("textbox")).toHaveValue("");
  });

  it("sends one answer when two presses land before the card redraws, and not after the box is cleared", async () => {
    const decision = publishOverride();
    const request = vi.spyOn(daemon, "request").mockImplementation(() => new Promise(() => {}));
    render(DecisionCard, { decision });
    const box = screen.getByRole("checkbox");
    const accept = screen.getByRole("button", { name: "Accept as is" });
    await fireEvent.click(box);
    await fireEvent.click(box);
    expect(accept).toBeDisabled();
    await fireEvent.click(box);
    accept.click();
    accept.click();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it("asks again when a later check round brings a different card into the same component", async () => {
    const decision = publishOverride();
    const view = render(DecisionCard, { decision });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.input(screen.getByRole("textbox"), { target: { value: "Round one only." } });
    const nextRound = {
      ...decision,
      id: "task-override-2",
      title: "Not done: acceptance",
      notDoneOpen: [{ check: "acceptance", items: ["AC-9"] }],
    } as typeof decision;
    await view.rerender({ decision: nextRound });
    expect(screen.getByRole("checkbox")).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Accept as is" })).toBeDisabled();
    expect(screen.getByRole("textbox")).toHaveValue("");
  });

  it("still asks for the acknowledgement when only the option label marks the override", async () => {
    const decision = publishOverride();
    const { notDoneAcceptAsIs: _flag, ...withoutFlag } = decision;
    render(DecisionCard, { decision: withoutFlag });
    expect(screen.getByRole("button", { name: "Accept as is" })).toBeDisabled();
    expect(screen.getByTestId("decision-not-done-override-warning")).toBeVisible();
  });

  it("asks for the acknowledgement on an override card the daemon did not mark always-escalate", async () => {
    const decision = { ...publishOverride(), severity: "normal" as const };
    render(DecisionCard, { decision });
    const accept = screen.getByRole("button", { name: "Accept as is" });
    expect(accept).toBeDisabled();
    await fireEvent.click(screen.getByRole("checkbox"));
    expect(accept).toBeEnabled();
  });

  it("names a refusal that arrives with a blank reason", async () => {
    const decision = publishOverride();
    vi.spyOn(daemon, "request").mockRejectedValueOnce({ code: "DAEMON.RPC_ERROR", message: "  " });
    render(DecisionCard, { decision });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Accept as is" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Not recorded (denied).");
  });

  it("names a failure that arrives without any message", async () => {
    const decision = publishOverride();
    vi.spyOn(daemon, "answerDecision").mockRejectedValueOnce(new Error("  "));
    render(DecisionCard, { decision });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Accept as is" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Not recorded (unknown).");
  });

  it("shows the override warning, note and acknowledgement in Arabic", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const decision = publishOverride();
    render(DecisionCard, { decision });
    expect(screen.getByTestId("decision-not-done-override-warning")).toHaveTextContent(i18n.t("decision.notDoneAcceptAsIsWarning"));
    expect(i18n.t("decision.notDoneAcceptAsIsWarning")).toMatch(/[\u0600-\u06FF]/);
    expect(screen.getByRole("textbox", { name: i18n.t("decision.notDoneAcceptAsIsNoteLabel") })).toHaveAttribute(
      "placeholder",
      i18n.t("decision.notDoneAcceptAsIsNotePlaceholder"),
    );
    expect(screen.getByRole("checkbox", { name: i18n.t("decision.ack") })).toHaveAccessibleDescription(
      i18n.t("decision.notDoneAcceptAsIsWarning"),
    );
  });

  it("projects WORKFLOW.COMPLETION.OVERRIDDEN and overridden_checks on WORKFLOW.COMPLETION.CHECKED", () => {
    applyStoredEvents(
      daemon.state,
      [
        storedEv("WORKFLOW.COMPLETION.CHECKED", {
          workflow_id: "wf-ov-1",
          project_id: "roombook",
          verdict: "not_finished",
          checks: [{ id: "exact_strings", ok: false, reason: "Not shown exact" }],
          asked_items: [],
          missing_items: [],
          summary: "Not shown exact",
        }),
        storedEv("WORKFLOW.COMPLETION.OVERRIDDEN", {
          workflow_id: "wf-ov-1",
          project_id: "roombook",
          overridden_checks: ["exact_strings"],
          principal: "local-uid:501",
        }),
      ],
      false,
      [],
    );
    expect(daemon.state.completions["wf-ov-1"]).toMatchObject({
      closed: true,
      overriddenChecks: ["exact_strings"],
    });
    applyStoredEvents(
      daemon.state,
      [
        storedEv("WORKFLOW.COMPLETION.CHECKED", {
          workflow_id: "wf-ov-1",
          project_id: "roombook",
          verdict: "all_done",
          checks: [{ id: "exact_strings", ok: true, reason: "Accepted as is by local-uid:501 (overrode exact_strings)." }],
          asked_items: [],
          missing_items: [],
          overridden_checks: ["exact_strings"],
          summary: "Merged into main (accepted as is despite exact_strings)",
        }),
      ],
      false,
      [],
    );
    expect(daemon.state.completions["wf-ov-1"]).toMatchObject({
      verdict: "all_done",
      overriddenChecks: ["exact_strings"],
    });
  });
});
