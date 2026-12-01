import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";

function published(): StoredEvent {
  return {
    seq: "1",
    event_id: "ev-1",
    type: "LAWH.DECISION.PUBLISHED",
    schema_version: 1,
    recorded_at: "2026-11-30T12:00:00Z",
    correlation_id: "corr-1",
    payload: {
      decisionId: "task-rev-1",
      projectId: "proj",
      title: "Who should review this work?",
      summary: "No independent reviewer is available. Review it yourself, or add another account.",
      url: "",
      severity: "normal",
      options: [
        { id: "accept", label: "Review it myself", votes: 0, recommended: true },
        { id: "add_account", label: "Add an account", votes: 0, recommended: false },
        { id: "retry", label: "Try again", votes: 0, recommended: false },
        { id: "reject", label: "Cancel", votes: 0, recommended: false },
      ],
      source: "task",
      taskKind: "reviewer",
      revision: 1,
      workflowId: "wf-1",
      subject: { stage_id: "plan" },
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

describe("No independent reviewer", () => {
  it("asks in plain words and offers review it myself, add an account, try again, cancel", () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-rev-1");
    expect(decision?.taskKind).toBe("reviewer");
    render(DecisionCard, { props: { decision: decision! } });
    expect(screen.getByText(/No independent reviewer is available/)).toBeInTheDocument();
    for (const id of ["accept", "add_account", "retry", "reject"]) {
      expect(screen.getByTestId(`decision-option-${id}`)).toBeInTheDocument();
    }
    expect(screen.getByTestId("decision-option-accept")).toHaveTextContent("Review it myself");
    expect(document.body.textContent?.toLowerCase()).not.toContain("orchestrator");
  });

  it("Add an account opens Settings → AI accounts without answering", async () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-rev-1")!;
    const answer = vi.spyOn(daemon, "answerDecision");
    const settings = vi.spyOn(ui, "showSettings").mockImplementation(() => {});
    render(DecisionCard, { props: { decision } });
    await fireEvent.click(screen.getByTestId("decision-option-add_account"));
    expect(settings).toHaveBeenCalledWith("providers", "accounts");
    expect(answer).not.toHaveBeenCalled();
  });

  it("Try again answers the task with retry", async () => {
    applyStoredEvents(daemon.state, [published()], false, []);
    const decision = daemon.state.decisions.find((d) => d.id === "task-rev-1")!;
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null, resumed: true });
    render(DecisionCard, { props: { decision } });
    await fireEvent.click(screen.getByTestId("decision-option-retry"));
    await vi.waitFor(() => expect(request).toHaveBeenCalled());
    const op = (request.mock.calls[0]?.[1] as { op: Record<string, unknown> }).op;
    expect(op["op"]).toBe("task_respond");
    expect(op["response"]).toBe("retry");
  });
});
