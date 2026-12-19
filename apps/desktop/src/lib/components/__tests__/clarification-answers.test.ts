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
});
