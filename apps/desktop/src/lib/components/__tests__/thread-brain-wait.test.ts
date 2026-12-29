// Benchmark cmp8 (setup 3): a Tamma AI run paused before merge on a question to the person. The
// thread said only "Answer it in Settings → Tamma AI → Runs waiting on an answer"; the person
// never found it and the run timed out. The question now shows under that note, in the thread,
// answerable there like the requirements and test-command cards.
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainWaits } from "../../brain/tamma-ai";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { handleEffect } from "../../app-effects";
import { ui } from "../../stores/ui.svelte";
import { waitingRows } from "../../workflows/chat-cards";
import OrcRow from "../canvas/OrcRow.svelte";
import OrcThread from "../canvas/OrcThread.svelte";

const NOTE = "Tamma AI paused this work and is waiting for your answer. Its question is below; the work carries on once you answer it.";

function stored(payload: Record<string, unknown>, seq = "1", eventId = "e-1"): StoredEvent {
  return {
    seq,
    event_id: eventId,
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
  vi.useRealTimers();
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

  it("shows a child run's wait under the root run's note and answers with the child run id", async () => {
    const row = pausedNote("run-cycle-root");
    tammaAi.waits = normalizeBrainWaits({
      count: 1,
      pending: [
        {
          run_id: "run-coding-child",
          root_run_id: "run-cycle-root",
          wait_id: "wait-child-1",
          stage_id: "green",
          kind: "escalation",
          reason_code: "needs_debug",
          question: "Continue debugging this coding step?",
          options: [
            { id: "retry", label: "Retry" },
            { id: "abort", label: "Cancel" },
          ],
          expires_at_ms: 0,
        },
      ],
    });
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(OrcRow, { props: { item: row } });
    const card = screen.getByTestId("brain-wait-card");
    expect(card).toHaveAttribute("data-run", "run-coding-child");
    await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(request).toHaveBeenCalledWith("daemon_call", {
      op: { op: "brain_run_respond", run_id: "run-coding-child", wait_id: "wait-child-1", choice: "retry" },
    });
  });

  it("triggers one coalesced wait refresh on live tamma_ai.waiting and tracks waiting rows", () => {
    const state = initialDaemonState();
    const fx: Effect[] = [];
    applyStoredEvents(
      state,
      [
        stored({ projectId: "roombook", text: NOTE, author: "orc", kind: "tamma_ai.waiting", runId: "run-cycle", workflowId: "wf-1", messageId: "m-wait-1" }, "1", "e-1"),
        stored({ projectId: "roombook", text: NOTE, author: "orc", kind: "tamma_ai.waiting", runId: "run-cycle-2", workflowId: "wf-2", messageId: "m-wait-2" }, "2", "e-2"),
      ],
      false,
      fx,
      false,
    );
    expect(fx.filter((e) => e.type === "brain.waits.refresh")).toHaveLength(1);
    const load = vi.spyOn(tammaAi, "loadWaits").mockResolvedValue([]);
    handleEffect({ type: "brain.waits.refresh" }, daemon, ui);
    expect(load).toHaveBeenCalledTimes(1);

    const row = state.threads["roombook"]!.find((r) => r.kind === "message") as MessageItem;
    expect(waitingRows([row], [], 1_000)).toEqual([]);
    const wait1 = waitsFor("run-cycle");
    const first = waitingRows([row], wait1, 2_000_000_000_000);
    expect(first).toEqual([{ id: row.id, since: 2_000_000_000_000, onlyWhenAtBottom: true }]);

    // A second wait later in the same run bumps `since` so VirtualStream scrolls it back into view when at the bottom.
    const wait2 = normalizeBrainWaits({
      count: 1,
      pending: [
        {
          run_id: "run-coding-child-2",
          root_run_id: "run-cycle",
          wait_id: "wait-second-2",
          stage_id: "green",
          kind: "question",
          question: "Second question?",
          options: [{ id: "ok", label: "OK" }],
          expires_at_ms: 0,
        },
      ],
    });
    const second = waitingRows([row], wait2, 2_000_000_060_000);
    expect(second).toEqual([{ id: row.id, since: 2_000_000_060_000, onlyWhenAtBottom: true }]);
  });

  it("emits no brain.waits.refresh effects when replaying 50 historical waiting notes", () => {
    const state = initialDaemonState();
    const fx: Effect[] = [];
    const history = Array.from({ length: 50 }, (_, i) =>
      stored(
        {
          projectId: "roombook",
          text: NOTE,
          author: "orc",
          kind: "tamma_ai.waiting",
          runId: `run-${i}`,
          workflowId: `wf-${i}`,
          messageId: `m-old-${i}`,
        },
        String(i + 1),
        `e-old-${i}`,
      ),
    );
    applyStoredEvents(state, history, true, fx, true);
    expect(fx.filter((e) => e.type === "brain.waits.refresh")).toHaveLength(0);
    expect(state.threads["roombook"]).toHaveLength(50);
  });

  it("ignores stale out-of-order loadWaits responses so a slow empty poll cannot erase a fresh card", async () => {
    let resolveSlow!: (v: unknown) => void;
    let resolveFast!: (v: unknown) => void;
    const slowPoll = new Promise((r) => {
      resolveSlow = r;
    });
    const fastRefresh = new Promise((r) => {
      resolveFast = r;
    });
    const request = vi
      .spyOn(daemon, "request")
      .mockImplementationOnce(() => slowPoll)
      .mockImplementationOnce(() => fastRefresh);

    const p1 = tammaAi.loadWaits();
    const p2 = tammaAi.loadWaits();
    resolveFast({
      count: 1,
      pending: [
        {
          run_id: "run-fresh",
          wait_id: "wait-1",
          stage_id: "green",
          kind: "question",
          question: "Fresh question?",
          options: [{ id: "ok", label: "OK" }],
          expires_at_ms: 0,
        },
      ],
    });
    await p2;
    expect(tammaAi.waits).toHaveLength(1);
    expect(tammaAi.waits[0]!.runId).toBe("run-fresh");

    // Delayed empty poll resolves afterwards and must be ignored.
    resolveSlow({ count: 0, pending: [] });
    await p1;
    expect(tammaAi.waits).toHaveLength(1);
    expect(tammaAi.waits[0]!.runId).toBe("run-fresh");

    // Also verify an in-flight loadWaits started before respond() cannot resurrect the answered wait.
    let resolveInFlight!: (v: unknown) => void;
    const inFlight = new Promise((r) => {
      resolveInFlight = r;
    });
    request
      .mockImplementationOnce(() => inFlight)
      .mockResolvedValueOnce({});
    const p3 = tammaAi.loadWaits();
    const ok = await tammaAi.respond(tammaAi.waits[0]!, "ok");
    expect(ok).toBe(true);
    expect(tammaAi.waits).toHaveLength(0);
    resolveInFlight({
      count: 1,
      pending: [
        {
          run_id: "run-fresh",
          wait_id: "wait-1",
          stage_id: "green",
          kind: "question",
          question: "Fresh question?",
          options: [{ id: "ok", label: "OK" }],
          expires_at_ms: 0,
        },
      ],
    });
    await p3;
    expect(tammaAi.waits).toHaveLength(0);
  });

  it("does not jump scrollTop when reading history in an 80-message thread, and keeps jump-to-latest visible", async () => {
    vi.useFakeTimers();
    const viewport = 600;
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.hasAttribute("data-virtual-scroller") ? viewport : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    const offsets = new WeakMap<Element, number>();
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(offsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value) {
      offsets.set(this, value);
    });
    vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
      if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
    });
    vi.spyOn(daemon, "request").mockResolvedValue({});
    vi.spyOn(daemon, "call").mockResolvedValue({});

    const T0 = 1_800_000_000_000;
    daemon.state.projects = [
      {
        id: "p",
        name: "p",
        scratch: false,
        branch: null,
        pr: null,
        status: "running",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];
    daemon.state.activeProjectId = "p";
    daemon.state.threads["p"] = [
      ...Array.from({ length: 79 }, (_, i): MessageItem => ({
        kind: "message",
        role: "user",
        id: `m${i}`,
        text: `Message ${i}`,
        at: T0 + i * 1000,
        author: "You",
        streaming: false,
      })),
      {
        kind: "message",
        role: "orc",
        id: "m-wait-tail",
        text: NOTE,
        at: T0 + 80_000,
        author: "Tamma",
        streaming: false,
        brainRunId: "run-history-wait",
      },
    ];

    render(OrcThread);
    const log = screen.getByTestId("orc-stream");
    await tick();
    await vi.advanceTimersByTimeAsync(64);
    await fireEvent.scroll(log);
    await tick();
    const bottomTop = log.scrollTop;
    expect(bottomTop).toBeGreaterThan(0);

    // Reader scrolls to the top to read history.
    log.scrollTop = 0;
    await fireEvent.scroll(log);
    await tick();
    expect(log.scrollTop).toBe(0);
    expect(screen.getByTestId("virtual-stream-jump-latest")).toBeInTheDocument();

    // A Brain wait arrives while the reader is at scrollTop = 0: must NOT jump scrollTop.
    tammaAi.waits = waitsFor("run-history-wait");
    await tick();
    await vi.advanceTimersByTimeAsync(120);
    await tick();
    expect(log.scrollTop).toBe(0);
    expect(screen.getByTestId("virtual-stream-jump-latest")).toBeInTheDocument();

    // When the reader jumps back to the bottom and a second wait arrives, auto-scroll keeps the bottom in view.
    await fireEvent.click(screen.getByTestId("virtual-stream-jump-latest"));
    await tick();
    await vi.advanceTimersByTimeAsync(64);
    await fireEvent.scroll(log);
    await tick();
    expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
    tammaAi.waits = normalizeBrainWaits({
      count: 1,
      pending: [
        {
          run_id: "run-history-wait",
          wait_id: "wait-second",
          stage_id: "green",
          kind: "question",
          question: "Follow-up?",
          options: [{ id: "ok", label: "OK" }],
          expires_at_ms: 0,
        },
      ],
    });
    await tick();
    await vi.advanceTimersByTimeAsync(64);
    expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  });

  it("cancels a paused Brain run via brain_run_cancel from BrainWaitCard", async () => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue({ cancelled: true });
    tammaAi.waits = waitsFor("run-stop-me");
    const item: MessageItem = {
      kind: "message",
      role: "orc",
      id: "m-stop",
      text: NOTE,
      at: 1000,
      author: "Tamma",
      streaming: false,
      brainRunId: "run-stop-me",
    };
    render(OrcRow, { item });
    await fireEvent.click(screen.getByTestId("brain-wait-stop"));
    expect(req).toHaveBeenCalledWith("daemon_call", {
      op: { op: "brain_run_cancel", run_id: "run-stop-me" },
    });
  });
});
