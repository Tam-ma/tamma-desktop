import { describe, expect, it } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import { applyStoredEvents } from "../stores/projection";
import { initialDaemonState } from "../stores/reducer";
import { buildOverviewModel, overviewStatusFingerprint } from "./model";
import { STATUS_BACKOFF_MAX_MS, STATUS_BACKOFF_MS, STATUS_RECHECK_DELAY_MS, STATUS_STALE_AFTER_MS, StatusAnswerStore } from "./status-answer.svelte";

const answer = (projectId: string, workflowId: string, status = "completed") => ({
  project_id: projectId,
  workflow_id: workflowId,
  status,
  answered_at: "2026-12-19T10:00:00.000Z",
  claims: [{ bucket: "done", entity_key: "run:x", statement: `from ${workflowId}`, waiting_on: null, source_id: "run:x", source_link: "tamma://workflow/x", state: "completed" }],
  stale_items: [],
  sources_checked: ["workflow runs"],
  computed_check_ok: true,
  link: `tamma://workflow/${workflowId}`,
});

/** A call whose answers the test releases one by one, in any order. */
function deferredCalls() {
  const pending: { op: DaemonOp; resolve: (v: unknown) => void; reject: (e: unknown) => void }[] = [];
  const call = (op: DaemonOp) => new Promise<unknown>((resolve, reject) => pending.push({ op, resolve, reject }));
  return { call, pending };
}

describe("StatusAnswerStore", () => {
  it("an older ask that answers last never overwrites a newer one", async () => {
    const store = new StatusAnswerStore();
    const { call, pending } = deferredCalls();
    const first = store.refresh("p1", call, "fp-1");
    const second = store.refresh("p1", call, "fp-2");
    pending[1]!.resolve(answer("p1", "wf-new"));
    await second;
    pending[0]!.resolve(answer("p1", "wf-old"));
    await first;
    const entry = store.get("p1")!;
    expect(entry.answer?.workflowId).toBe("wf-new");
    expect(entry.asked).toBe("fp-2");
    expect(entry.loading).toBe(false);
  });

  it("keeps each project's answer apart when the person switches project mid-ask", async () => {
    const store = new StatusAnswerStore();
    const { call, pending } = deferredCalls();
    const a = store.refresh("p1", call, "fp-a");
    const b = store.refresh("p2", call, "fp-b");
    expect(pending.map((p) => p.op)).toEqual([
      { op: "workflow_status_answer", project_id: "p1" },
      { op: "workflow_status_answer", project_id: "p2" },
    ]);
    pending[1]!.resolve(answer("p2", "wf-2"));
    pending[0]!.resolve(answer("p1", "wf-1"));
    await Promise.all([a, b]);
    expect(store.get("p1")!.answer?.workflowId).toBe("wf-1");
    expect(store.get("p2")!.answer?.workflowId).toBe("wf-2");
  });

  it("an unfinished check is an error that keeps the last good answer, and is asked again", async () => {
    const store = new StatusAnswerStore();
    await store.refresh("p1", async () => answer("p1", "wf-good"), "fp-1");
    await store.refresh("p1", async () => answer("p1", "wf-bad", "failed"), "fp-2");
    const entry = store.get("p1")!;
    expect(entry.answer?.workflowId).toBe("wf-good");
    expect(entry.error).toEqual({ kind: "incomplete", workflowId: "wf-bad" });
    expect(entry.asked).toBe("fp-2");
  });

  it("tammad's own 'did not finish' error is the same unfinished state; any other failure keeps its text", async () => {
    const store = new StatusAnswerStore();
    await store.refresh("p1", async () => {
      throw { code: "STATUS_ANSWER.INCOMPLETE", message: "The status check did not finish (the run is running)." };
    });
    expect(store.get("p1")!.error).toEqual({ kind: "incomplete", workflowId: null });
    // Through the shell, tammad's error names the run (only its id and state cross over).
    await store.refresh("p1", async () => {
      throw { code: "STATUS_ANSWER.INCOMPLETE", message: "x", details: { workflow_id: "wf-stopped", status: "running" } };
    });
    expect(store.get("p1")!.error).toEqual({ kind: "incomplete", workflowId: "wf-stopped" });
    await store.refresh("p1", async () => {
      throw { code: "DAEMON.UNAVAILABLE", message: "Tamma isn't running" };
    });
    expect(store.get("p1")!.error).toEqual({ kind: "failed", message: "Tamma isn't running" });
  });

  it("an answer goes stale after a while, so reopening the Overview asks again", async () => {
    const store = new StatusAnswerStore();
    await store.refresh("p1", async () => answer("p1", "wf-1"), "fp", 1_000);
    expect(store.isStale("p1", 1_000 + STATUS_STALE_AFTER_MS - 1)).toBe(false);
    expect(store.isStale("p1", 1_000 + STATUS_STALE_AFTER_MS)).toBe(true);
    expect(store.isStale("p-unknown", 0)).toBe(true);
  });

  describe("when to ask (nextAsk)", () => {
    const T0 = 1_000_000;

    it("asks at once when nothing was ever asked, and waits while an ask is out", async () => {
      const store = new StatusAnswerStore();
      expect(store.nextAsk("p1", "fp-1", T0)).toBe(0);
      const { call, pending } = deferredCalls();
      void store.refresh("p1", call, "fp-1", T0);
      expect(store.nextAsk("p1", "fp-1", T0)).toBeNull();
      // Records that change during the ask are not lost: they are planned once it settles.
      expect(store.nextAsk("p1", "fp-2", T0)).toBeNull();
      pending[0]!.resolve(answer("p1", "wf-1"));
      await Promise.resolve();
      await Promise.resolve();
      expect(store.nextAsk("p1", "fp-2", T0)).toBe(STATUS_RECHECK_DELAY_MS);
      expect(store.nextAsk("p1", "fp-1", T0)).toBeNull();
    });

    it("asks at once when the answer has gone stale and nothing failed", async () => {
      const store = new StatusAnswerStore();
      await store.refresh("p1", async () => answer("p1", "wf-1"), "fp-1", T0);
      expect(store.nextAsk("p1", "fp-1", T0 + STATUS_STALE_AFTER_MS)).toBe(0);
    });

    it("after a failure, keeps the debounce, and retries the same records once the back-off ends", async () => {
      const store = new StatusAnswerStore();
      const fail = async () => {
        throw { code: "DAEMON.UNAVAILABLE", message: "down" };
      };
      await store.refresh("p1", fail, "fp-1", T0);
      // Same records: retried when the back-off ends, not before (the back-off is a floor, not a stop).
      expect(store.nextAsk("p1", "fp-1", T0)).toBe(STATUS_BACKOFF_MS);
      expect(store.nextAsk("p1", "fp-1", T0 + STATUS_BACKOFF_MS - 100)).toBe(100);
      expect(store.nextAsk("p1", "fp-1", T0 + STATUS_BACKOFF_MS)).toBe(0);
      // Changed records: never sooner than the debounce, nor before the back-off ends.
      expect(store.nextAsk("p1", "fp-2", T0)).toBe(STATUS_BACKOFF_MS);
      expect(store.nextAsk("p1", "fp-2", T0 + STATUS_BACKOFF_MS - 100)).toBe(STATUS_RECHECK_DELAY_MS);
    });

    it("doubles the back-off with each failure up to a cap, and a good answer resets it", async () => {
      const store = new StatusAnswerStore();
      const fail = async () => {
        throw { code: "DAEMON.UNAVAILABLE", message: "down" };
      };
      let now = T0;
      const waits: number[] = [];
      for (let i = 0; i < 8; i++) {
        await store.refresh("p1", fail, `fp-${i}`, now);
        waits.push(store.get("p1")!.retryAt! - now);
        now += 1;
      }
      expect(waits.slice(0, 3)).toEqual([STATUS_BACKOFF_MS, 2 * STATUS_BACKOFF_MS, 4 * STATUS_BACKOFF_MS]);
      expect(Math.max(...waits)).toBe(STATUS_BACKOFF_MAX_MS);
      await store.refresh("p1", async () => answer("p1", "wf-1"), "fp-ok", now);
      expect(store.get("p1")!.failures).toBe(0);
      expect(store.get("p1")!.retryAt).toBeNull();
      expect(store.nextAsk("p1", "fp-new", now)).toBe(STATUS_RECHECK_DELAY_MS);
    });
  });

  describe("closed loop with projected store events", () => {
    it("running status-answer and projecting its own workflow and sub-thread events never triggers another check while idle", async () => {
      const daemonState = initialDaemonState();
      let seq = 1;
      const emit = (type: string, payload: Record<string, unknown>) => {
        applyStoredEvents(
          daemonState,
          [
            {
              seq: String(seq++),
              event_id: `ev-${seq}`,
              type,
              recorded_at: "2026-12-27T18:00:00.000Z",
              payload,
            } as never,
          ],
          false,
          [],
        );
      };

      emit("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "demo", registered: true });

      const store = new StatusAnswerStore();
      let now = 10_000;
      let calls = 0;
      const fp = () => overviewStatusFingerprint(daemonState, [], "p1", store.ownRunIds("p1"));

      // Simulates tammad running `status-answer` and emitting its workflow + 5 stage sub-threads.
      const runStatusAnswer = async () => {
        calls += 1;
        const wfId = `wf-status-${calls}`;
        emit("WORKFLOW.RUN.STARTED", {
          project_id: "p1",
          workflow_id: wfId,
          definition_id: "status-answer",
          title: "Status check",
        });
        for (const stage of ["gather", "reconcile", "check", "answer", "publish"]) {
          const stId = `${wfId}:${stage}`;
          emit("SUBTHREAD.SPAWN.RECORDED", {
            projectId: "p1",
            workflowId: wfId,
            subThreadId: stId,
            agent: "status",
            title: stage,
            status: "running",
          });
          emit("SUBTHREAD.STATUS.CHANGED", {
            projectId: "p1",
            workflowId: wfId,
            subThreadId: stId,
            status: "done",
          });
        }
        emit("WORKFLOW.RUN.COMPLETED", {
          project_id: "p1",
          workflow_id: wfId,
          definition_id: "status-answer",
        });
        return answer("p1", wfId);
      };

      // Initial ask when Overview opens.
      expect(store.nextAsk("p1", fp(), now)).toBe(0);
      await store.refresh("p1", runStatusAnswer, fp(), now);
      expect(calls).toBe(1);

      // Overview stays open and idle for 2 minutes: zero further asks and zero new events.
      const seqAfterFirst = seq;
      for (let step = 0; step < 80; step++) {
        now += STATUS_RECHECK_DELAY_MS;
        expect(store.nextAsk("p1", fp(), now)).toBeNull();
      }
      expect(calls).toBe(1);
      expect(seq).toBe(seqAfterFirst);

      // Overview model also omits status-answer's own sub-threads and runs.
      const overview = buildOverviewModel({ state: daemonState, approvals: [], lawhEnabled: false });
      expect(overview.byUser).toHaveLength(0);
      expect(overview.byRole).toHaveLength(0);
      expect(overview.tree?.children).toHaveLength(0);

      // An unrelated real workflow still triggers one re-check after the debounce, then goes idle.
      emit("WORKFLOW.RUN.STARTED", {
        project_id: "p1",
        workflow_id: "wf-real-1",
        definition_id: "implement",
        title: "Real task",
      });
      expect(store.nextAsk("p1", fp(), now)).toBe(STATUS_RECHECK_DELAY_MS);
      now += STATUS_RECHECK_DELAY_MS;
      await store.refresh("p1", runStatusAnswer, fp(), now);
      expect(calls).toBe(2);
      now += STATUS_RECHECK_DELAY_MS;
      expect(store.nextAsk("p1", fp(), now)).toBeNull();
    });

    it("ignores any event tagged with a status-answer workflowId even if WORKFLOW.RUN.STARTED was not projected", async () => {
      const daemonState = initialDaemonState();
      const store = new StatusAnswerStore();
      let now = 20_000;
      const fp = () => overviewStatusFingerprint(daemonState, [], "p1", store.ownRunIds("p1"));
      const initialFp = fp();

      await store.refresh(
        "p1",
        async () => {
          daemonState.subThreads.push({
            id: "st-future-side-effect",
            projectId: "p1",
            workflowId: "wf-future-1",
            agent: "status",
            title: "future",
            status: "done",
            lines: [],
          });
          return answer("p1", "wf-future-1");
        },
        initialFp,
        now,
      );

      now += STATUS_RECHECK_DELAY_MS;
      expect(store.nextAsk("p1", fp(), now)).toBeNull();
    });
  });
});
