import { describe, expect, it } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import { STATUS_STALE_AFTER_MS, StatusAnswerStore } from "./status-answer.svelte";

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
    expect(entry.fingerprint).toBe("fp-2");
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
    // A failed ask records no fingerprint: the same records are asked about again.
    expect(entry.fingerprint).toBeNull();
    expect(store.refreshIfChanged("p1", "fp-2", async () => answer("p1", "wf-retry"))).not.toBeNull();
  });

  it("tammad's own 'did not finish' error is the same unfinished state; any other failure keeps its text", async () => {
    const store = new StatusAnswerStore();
    await store.refresh("p1", async () => {
      throw { code: "STATUS_ANSWER.INCOMPLETE", message: "The status check did not finish (the run is running)." };
    });
    expect(store.get("p1")!.error).toEqual({ kind: "incomplete", workflowId: null });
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
});
