import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";

function published(): StoredEvent {
  return {
    seq: "1",
    event_id: "ev-1",
    type: "LAWH.DECISION.PUBLISHED",
    schema_version: 1,
    recorded_at: "2026-12-01T12:00:00Z",
    correlation_id: "corr-1",
    payload: {
      decisionId: "task-clarify-1",
      projectId: "proj",
      title: "Clarify issue ISSUE-1",
      summary: "2 open question(s) block planning.",
      url: "",
      severity: "normal",
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
        { id: "escalate", label: "Escalate", votes: 0, recommended: false },
      ],
      source: "task",
      taskKind: "clarification",
      revision: 1,
      workflowId: "wf-1",
      subject: {
        kind: "document",
        id: "doc-1",
        revision: "0",
        questions: [
          { questionId: "a1", question: "Is the limit per account or per key?", impact: "high" },
          { questionId: "constructor", question: "What does a limited caller get back?", impact: "medium" },
        ],
      },
    },
    tags: [],
  };
}

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  resetStore();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetStore();
});

describe("A clarity check's questions", () => {
  it("each get an answer field, and Accept without answers is not offered", () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-1")!;
    expect(decision.questions?.map((q) => q.id)).toEqual(["a1", "constructor"]);
    render(DecisionCard, { props: { decision } });
    expect(screen.getByText("Is the limit per account or per key?")).toBeInTheDocument();
    expect(screen.getByTestId("clarification-answer-a1")).toBeInTheDocument();
    expect(screen.getByTestId("clarification-answer-constructor")).toBeInTheDocument();
    expect(screen.queryByTestId("decision-option-accept")).toBeNull();
    expect(screen.getByTestId("decision-option-request_revision")).toHaveTextContent("Reply in your own words");
    expect(screen.getByTestId("clarification-submit")).toBeDisabled();
  });

  it("keeps a tall clarification form in the card flow below its badges and heading", () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-1")!;
    decision.severity = "always_escalate";
    decision.questions!.push({ id: "third", text: "What should happen after a retry?", impact: null });
    render(DecisionCard, { props: { decision, compact: true } });

    const form = screen.getByTestId("clarification-answers");
    expect(screen.getByTestId("decision-required")).toAppearBefore(screen.getByRole("heading"));
    expect(screen.getByRole("heading")).toAppearBefore(form);
    expect(screen.getAllByRole("textbox")).toHaveLength(3);
    // A sticky ancestor pins the entire form over the title in a short conversation pane.
    for (const control of [screen.getByRole("checkbox"), form, screen.getByTestId("clarification-submit")]) {
      expect(control.closest(".sticky")).toBeNull();
    }
  });

  it("sends the answers with the task response", async () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-1")!;
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null });
    render(DecisionCard, { props: { decision } });
    await fireEvent.input(screen.getByTestId("clarification-answer-a1"), { target: { value: "  Per account. " } });
    await fireEvent.click(screen.getByTestId("clarification-submit"));
    const respondOp = () =>
      request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op).find((o) => o["op"] === "task_respond");
    await vi.waitFor(() => expect(respondOp()).toBeDefined());
    const op = respondOp()!;
    expect(op["response"]).toBe("accept");
    expect(op["answers"]).toEqual([{ questionId: "a1", answer: "Per account." }]);
  });

  it("offers both readings of behaviour nobody decided, or the person's own words", async () => {
    const ev = published();
    const subject = (ev.payload as Record<string, unknown>)["subject"] as Record<string, unknown>;
    const point = (questionId: string) => ({
      questionId,
      question: `Case ${questionId}`,
      impact: "high",
      built: `built ${questionId}`,
      other: `other ${questionId}`,
      example: { when: "a meeting yesterday", built: "error 400", other: "it is saved" },
      avoided: ["past dates are skipped"],
    });
    subject["questions"] = [point("p1"), point("p2"), point("p3"), point("p4")];
    applyStoredEvents(daemon.state, [ev], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-1")!;
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null });
    render(DecisionCard, { props: { decision } });
    const p1 = screen.getByTestId("undecided-question-p1");
    for (const text of ["Case p1", "built p1", "other p1", "a meeting yesterday", "error 400", "it is saved", "past dates are skipped"]) {
      expect(p1).toHaveTextContent(text);
    }
    // Nothing is chosen for the person.
    expect(screen.getAllByRole("radio").filter((r) => (r as HTMLInputElement).checked)).toEqual([]);
    expect(screen.getByTestId("clarification-submit")).toBeDisabled();
    await fireEvent.click(screen.getByTestId("undecided-keep-p1"));
    await fireEvent.click(screen.getByTestId("undecided-other-p2"));
    // Own words take the place of a choice, and a choice the place of own words.
    await fireEvent.click(screen.getByTestId("undecided-keep-p3"));
    await fireEvent.input(screen.getByTestId("clarification-answer-p3"), { target: { value: "Warn, then save." } });
    expect(screen.getByTestId("undecided-keep-p3")).not.toBeChecked();
    await fireEvent.click(screen.getByTestId("clarification-submit"));
    const respondOp = () =>
      request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op).find((o) => o["op"] === "task_respond");
    await vi.waitFor(() => expect(respondOp()).toBeDefined());
    expect(respondOp()!["answers"]).toEqual([
      { questionId: "p1", answer: "keep" },
      { questionId: "p2", answer: "other" },
      { questionId: "p3", answer: "Warn, then save." },
    ]);
  });

  it("an escalated clarification card sends its answers too", async () => {
    const ev = published();
    (ev.payload as Record<string, unknown>)["escalated"] = true;
    applyStoredEvents(daemon.state, [ev], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-1")!;
    expect(decision.escalated).toBe(true);
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null });
    render(DecisionCard, { props: { decision } });
    await fireEvent.input(screen.getByTestId("clarification-answer-constructor"), { target: { value: "HTTP 429" } });
    await fireEvent.click(screen.getByTestId("clarification-submit"));
    const respondOp = () =>
      request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op).find((o) => o["op"] === "task_respond");
    await vi.waitFor(() => expect(respondOp()).toBeDefined());
    expect(respondOp()!["answers"]).toEqual([{ questionId: "constructor", answer: "HTTP 429" }]);
  });

  it("Open points in the requirements card exposes labelled textboxes, explains disabled Send answers when ack is unchecked, and keeps Reply/Reject/Escalate enabled", async () => {
    const q1 =
      'When moving "this and following" to another room, should all following meetings move to the selected room or retain their respective rooms?';
    const q2 =
      'After individual meetings have been moved, should "following" be determined by original series order or current scheduled start time?';
    const ev: StoredEvent = {
      seq: "2",
      event_id: "ev-open-points",
      type: "LAWH.DECISION.PUBLISHED",
      schema_version: 1,
      recorded_at: "2026-12-22T17:11:30Z",
      correlation_id: "corr-open-points",
      payload: {
        decisionId: "task-open-points-1",
        projectId: "default",
        title: "Open points in the requirements",
        summary: "2 point(s) in the approved requirements are still open. Only you can settle them; Tamma will not guess. Answer them to start planning.",
        url: "",
        severity: "always_escalate",
        options: [
          { id: "accept", label: "Accept", votes: 0, recommended: true },
          { id: "request_revision", label: "Reply in your own words", votes: 0, recommended: false },
          { id: "reject", label: "Reject", votes: 0, recommended: false },
          { id: "escalate", label: "Escalate", votes: 0, recommended: false },
        ],
        source: "task",
        taskKind: "clarification",
        revision: 1,
        workflowId: "wf-roombook",
        subject: {
          kind: "requirements",
          id: "requirements-req-1",
          revision: "abc123",
          questions: [
            { questionId: "op-1", question: q1, impact: "high" },
            { questionId: "op-2", question: q2, impact: "high" },
          ],
        },
      },
      tags: [],
    };
    applyStoredEvents(daemon.state, [ev], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-open-points-1")!;
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null });
    render(DecisionCard, { props: { decision } });

    // Both textareas are directly targetable by accessible textbox role + question name, while the
    // duplicate static span is aria-hidden so assistive tools target the textbox rather than text.
    const box1 = screen.getByRole("textbox", { name: q1 });
    const box2 = screen.getByRole("textbox", { name: q2 });
    expect(screen.getByText(q1)).toHaveAttribute("aria-hidden", "true");
    expect(screen.getByText(q2)).toHaveAttribute("aria-hidden", "true");

    // Before the acknowledgement box is checked (e.g. scrolled out of view in chat):
    // Reject, Escalate, and Reply in your own words MUST stay enabled, and Send answers shows
    // an inline hint explaining why it is still disabled.
    expect(screen.getByTestId("decision-option-request_revision")).toBeEnabled();
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    expect(screen.getByTestId("decision-option-escalate")).toBeEnabled();
    expect(screen.getByTestId("clarification-ack-hint")).toBeInTheDocument();

    // Typing answers works immediately even before checking the acknowledgement box.
    await fireEvent.input(box1, { target: { value: "Move all following meetings to the new room." } });
    await fireEvent.input(box2, { target: { value: "Use current scheduled start time." } });
    expect(screen.getByTestId("clarification-submit")).toBeDisabled();

    // Checking the acknowledgement box clears the hint, enables Send answers, and sends both answers.
    await fireEvent.click(screen.getByRole("checkbox"));
    expect(screen.queryByTestId("clarification-ack-hint")).toBeNull();
    expect(screen.getByTestId("clarification-submit")).toBeEnabled();
    await fireEvent.click(screen.getByTestId("clarification-submit"));
    const respondOp = () =>
      request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op).find((o) => o["op"] === "task_respond");
    await vi.waitFor(() => expect(respondOp()).toBeDefined());
    expect(respondOp()!["answers"]).toEqual([
      { questionId: "op-1", answer: "Move all following meetings to the new room." },
      { questionId: "op-2", answer: "Use current scheduled start time." },
    ]);
  });

  it("still requires acknowledgement for destructive options like delete, discard, or abort", async () => {
    const ev: StoredEvent = {
      seq: "3",
      event_id: "ev-destructive-ack",
      type: "LAWH.DECISION.PUBLISHED",
      schema_version: 1,
      recorded_at: "2026-12-22T17:12:00Z",
      correlation_id: "corr-destructive-ack",
      payload: {
        decisionId: "task-destructive-ack-1",
        projectId: "proj",
        title: "Confirm destructive action",
        summary: "Requires explicit acknowledgement.",
        url: "",
        severity: "always_escalate",
        options: [
          { id: "delete_branch", label: "Delete branch", votes: 0, recommended: false },
          { id: "discard_changes", label: "Discard changes", votes: 0, recommended: false },
          { id: "abort_run", label: "Abort run", votes: 0, recommended: false },
          { id: "reject", label: "Reject", votes: 0, recommended: false },
          { id: "escalate", label: "Escalate", votes: 0, recommended: false },
        ],
        source: "task",
        taskKind: "action",
        revision: 1,
        workflowId: "wf-1",
      },
      tags: [],
    };
    applyStoredEvents(daemon.state, [ev], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-destructive-ack-1")!;
    render(DecisionCard, { props: { decision } });

    // Reject and Escalate stay enabled; destructive options stay disabled until ack is checked.
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    expect(screen.getByTestId("decision-option-escalate")).toBeEnabled();
    expect(screen.getByTestId("decision-option-delete_branch")).toBeDisabled();
    expect(screen.getByTestId("decision-option-discard_changes")).toBeDisabled();
    expect(screen.getByTestId("decision-option-abort_run")).toBeDisabled();

    await fireEvent.click(screen.getByRole("checkbox"));
    expect(screen.getByTestId("decision-option-delete_branch")).toBeEnabled();
    expect(screen.getByTestId("decision-option-discard_changes")).toBeEnabled();
    expect(screen.getByTestId("decision-option-abort_run")).toBeEnabled();
  });
});
