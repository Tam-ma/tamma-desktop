// Benchmark cmp8 (setup 3): a Tamma AI run paused before merge on a question to the person. The
// thread said only "Answer it in Settings → Tamma AI → Runs waiting on an answer"; the person
// never found it and the run timed out. The question now shows under that note, in the thread,
// answerable there like the requirements and test-command cards.
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainWaits } from "../../brain/tamma-ai";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";

const NOTE = "Tamma AI paused this work and is waiting for your answer. Its question is below; the work carries on once you answer it.";

function stored(payload: Record<string, unknown>): StoredEvent {
  return {
    seq: "1",
    event_id: "e-1",
    type: "ORC.MESSAGE.APPENDED",
    schema_version: 1,
    recorded_at: "2026-12-16T00:48:43Z",
    correlation_id: "c-1",
    payload,
    tags: [],
  };
}

function waitsFor(runId: string) {
  return normalizeBrainWaits({
    count: 1,
    pending: [
      {
        run_id: runId,
        wait_id: "wait-checks-7",
        stage_id: "merge_local",
        kind: "escalation",
        reason_code: "done_checks_failed",
        question: "The change still fails Tamma's done checks after the repair rounds this run allows. Allow one more repair round?",
        options: [
          { id: "repair", label: "Allow one more repair round" },
          { id: "abort", label: "Cancel request" },
        ],
        expires_at_ms: 0,
      },
    ],
  });
}

function pausedNote(runId: string): MessageItem {
  const state = initialDaemonState();
  const fx: Effect[] = [];
  applyStoredEvents(
    state,
    [stored({ projectId: "gridcalc", text: NOTE, author: "orc", kind: "tamma_ai.waiting", runId, workflowId: "wf-1", messageId: "m-1" })],
    true,
    fx,
  );
  const row = state.threads["gridcalc"]?.find((r) => r.kind === "message");
  expect(row).toBeDefined();
  return row as MessageItem;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  tammaAi.waits = [];
  Object.assign(daemon.state, initialDaemonState());
});

describe("a Tamma AI run paused on a question", () => {
  it("shows the question under the thread's note and answers it there", async () => {
    const row = pausedNote("run-premerge");
    expect(row.brainRunId).toBe("run-premerge");
    tammaAi.waits = [...waitsFor("run-premerge"), ...waitsFor("run-other")];
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(OrcRow, { props: { item: row } });
    // Only this run's question, with its options, in the thread.
    const cards = screen.getAllByTestId("brain-wait-card");
    expect(cards).toHaveLength(1);
    expect(cards[0]).toHaveAttribute("data-run", "run-premerge");
    expect(screen.getByTestId("brain-wait-question")).toHaveTextContent("Allow one more repair round?");
    await fireEvent.click(screen.getByRole("button", { name: "Allow one more repair round" }));
    expect(request).toHaveBeenCalledWith("daemon_call", {
      op: { op: "brain_run_respond", run_id: "run-premerge", wait_id: "wait-checks-7", choice: "repair" },
    });
  });

  it("shows no card on an ordinary reply, or once the question is answered", () => {
    tammaAi.waits = waitsFor("run-premerge");
    const plain = { ...pausedNote("run-premerge"), brainRunId: null };
    render(OrcRow, { props: { item: plain } });
    expect(screen.queryByTestId("brain-wait-card")).toBeNull();
    cleanup();
    tammaAi.waits = [];
    render(OrcRow, { props: { item: pausedNote("run-premerge") } });
    expect(screen.queryByTestId("brain-wait-card")).toBeNull();
  });
});
