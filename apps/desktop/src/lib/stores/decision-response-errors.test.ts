import { describe, expect, it, vi } from "vitest";
import type { LawhDecision } from "../ipc/types";
import { DaemonStore } from "./daemon.svelte";

function card(id: string): LawhDecision {
  return { id, title: "Review", summary: "", projectId: "project", at: 1, status: "pending",
    severity: "normal", url: "", options: [], lockedOption: null, myVote: null,
    ...(id.startsWith("task-") ? { source: "task", taskRevision: 4 } : { source: "lawh", revision: 3, answerSeq: 2 }),
  };
}

describe.each(["task-review", "page-review"])("decision failures for %s", id => {
  it.each([
    ["DAEMON.CLOSED", "unknown"], ["DAEMON.TIMEOUT", "unknown"], ["DAEMON.IO", "unknown"], ["REFUSED", "denied"],
  ])("preserves the pending card on %s while submitting", async (code, state) => {
    const store = new DaemonStore();
    store.state.decisions = [card(id)];
    vi.spyOn(store, "request").mockRejectedValue({ code, message: "Unavailable" });
    expect(await store.answerDecision(id, "accept")).toMatchObject({ state, code });
    expect(store.state.decisions[0]).toMatchObject({ status: "pending", lockedOption: null });
  });

  it.each(["DAEMON.CLOSED", "DAEMON.TIMEOUT", "DAEMON.IO", "DENIED"])("classifies a failed prerequisite read with %s", async code => {
    const store = new DaemonStore();
    vi.spyOn(store, "request").mockRejectedValue({ code, message: "Cannot read" });
    expect(await store.answerDecision(id, "accept")).toMatchObject({ state: code === "DENIED" ? "denied" : "unknown", code });
    expect(store.state.decisions).toEqual([]);
  });

  it("reports a revision conflict even if the follow-up refresh also fails", async () => {
    const store = new DaemonStore();
    store.state.decisions = [card(id)];
    const request = vi.spyOn(store, "request").mockRejectedValueOnce({ code: "DAEMON.CONFLICT", message: "Changed" })
      .mockRejectedValueOnce({ code: "DAEMON.IO", message: "Refresh unavailable" });
    expect(await store.answerDecision(id, "accept")).toMatchObject({ state: "conflict", code: "DAEMON.CONFLICT" });
    expect(request.mock.calls[1]).toEqual(["daemon_call", { op: expect.objectContaining({ op: id.startsWith("task-") ? "task_inbox" : "lawh_decisions" }) }]);
    expect(store.state.decisions[0]?.status).toBe("pending");
  });

  it("reports a missing card after a successful empty inbox read", async () => {
    const store = new DaemonStore();
    vi.spyOn(store, "request").mockResolvedValue({});
    expect(await store.answerDecision(id, "accept")).toMatchObject({ state: "denied", code: id.startsWith("task-") ? "TASK.NOT_FOUND" : "LAWH.NOT_FOUND" });
    expect(store.state.decisions).toEqual([]);
  });
});

describe("task documents", () => {
  it("leaves an absent or malformed document retryable and caches the next usable body", async () => {
    const store = new DaemonStore();
    store.state.decisions = [{ ...card("task-review"), documentId: "doc", documentType: "plan" }];
    const request = vi.spyOn(store, "request").mockRejectedValueOnce(new Error("Busy"))
      .mockResolvedValueOnce({ envelope: { body: [] } })
      .mockResolvedValueOnce({ envelope: { body: { title: "Release" }, document_type: "review" } });
    expect(await store.loadDecisionDocument("task-missing")).toBeNull();
    expect(await store.loadDecisionDocument("task-review")).toBeNull();
    expect(await store.loadDecisionDocument("task-review")).toEqual({ title: "Release" });
    expect(await store.loadDecisionDocument("task-review")).toEqual({ title: "Release" });
    expect(request).toHaveBeenCalledTimes(3);
    expect(store.state.decisions[0]).toMatchObject({ documentType: "review", documentBody: { title: "Release" } });
  });

  it("keeps a confirmed task answer when its earlier document read finishes", async () => {
    const store = new DaemonStore();
    const id = "task-review";
    store.state.decisions = [{ ...card(id), documentId: "doc" }];
    let finish!: (value: unknown) => void;
    vi.spyOn(store, "request").mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce({ task: { task_id: "task-review", project_id: "project", kind: "acceptance", state: "resolved", revision: 5, response: { decision: "accept" } } });
    const reading = store.loadDecisionDocument(id);
    expect(await store.answerDecision(id, "accept")).toMatchObject({ state: "committed", settled: true });
    finish({ envelope: { body: { title: "Review" } } });
    await reading;
    expect(store.state.decisions[0]).toMatchObject({ status: "decided", taskRevision: 5, lockedOption: "accept", documentBody: { title: "Review" } });
  });
});
