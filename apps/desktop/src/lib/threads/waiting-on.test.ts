import { describe, expect, it } from "vitest";
import { normalizeNode } from "./tree";

describe("a thread's own limit wait", () => {
  it("reads the accounts the thread waits on, and none for other waits", () => {
    const waiting = normalizeNode({ thread_id: "t1", work_state: "idle", last_error: "suspended: all_candidates_unavailable", waiting_on: ["glm"] });
    expect(waiting?.waitingOn).toEqual(["glm"]);
    const signedOut = normalizeNode({ thread_id: "t2", work_state: "idle", last_error: "suspended: all_candidates_unavailable", waiting_on: [] });
    expect(signedOut?.waitingOn).toEqual([]);
  });
});
