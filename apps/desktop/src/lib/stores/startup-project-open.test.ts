import { afterEach, expect, it, vi } from "vitest";
import { StartTransport } from "../../test/fixtures/start-transport";
import type { DaemonOp } from "../ipc/daemon-ops";
import type { StoredEvent } from "../ipc/types";
import { DaemonStore } from "./daemon.svelte";
import { repoSearchEnd } from "./reducer";

afterEach(() => { vi.restoreAllMocks(); });

const event = (seq: string, type: string, payload: Record<string, unknown>) =>
  ({ seq, event_id: `e${seq}`, type, payload, tags: [], correlation_id: "c", schema_version: 1, recorded_at: "2026-12-20T12:00:00Z" }) satisfies StoredEvent;
const registered = (seq: string, id: string) => event(seq, "PROJECT.REGISTRATION.RECORDED", { projectId: id, name: id, registered: true });

/** A page of the daemon's history, as it arrives at startup and again after a reconnect. */
function replay(store: DaemonStore, t: StartTransport, events: StoredEvent[], reset = true) {
  t.sink!({ kind: "tammad.events", events, highWater: events.at(-1)!.seq, reset, replay: true });
  store.flushNow();
}

function watched() {
  const store = new DaemonStore();
  const calls: DaemonOp[] = [];
  vi.spyOn(store, "call").mockImplementation(async (op) => {
    calls.push(op);
    return (op.op === "project_repos_discover" ? { skipped: false, workflow_id: "wf", status: "completed", outputs: {} } : {}) as never;
  });
  const opens = (op: DaemonOp["op"]) => calls.filter((c) => c.op === op).map((c) => ("project_id" in c ? c.project_id : ""));
  return { store, opens };
}

it("the project already active at startup is opened without being selected, once, also across reconnects", async () => {
  const { store, opens } = watched();
  const first = new StartTransport([{ ok: true }]);
  try {
    await store.start(first);
    expect(opens("project_repos_discover")).toEqual([]);
    expect(repoSearchEnd(store.state, "shop")).toBe("");
    replay(store, first, [registered("1", "shop")]);
    expect(store.state.activeProjectId).toBe("shop");
    expect(opens("project_repos_discover")).toEqual(["shop"]);
    expect(opens("repo_hygiene_run")).toEqual(["shop"]);
    await vi.waitFor(() => expect(repoSearchEnd(store.state, "shop")).toBe("done"));
    // Later events, a dropped connection that comes back, and two full reconnects.
    replay(store, first, [registered("2", "shop")], false);
    first.sink!({ kind: "tammad.connection", state: "disconnected", reason: "gone" });
    first.sink!({ kind: "tammad.connection", state: "connected" });
    replay(store, first, [registered("1", "shop")]);
    for (let n = 0; n < 2; n += 1) {
      const again = new StartTransport([{ ok: true }]);
      await store.reconnect(again);
      replay(store, again, [registered("1", "shop")]);
    }
    expect(store.state.activeProjectId).toBe("shop");
    expect(opens("project_repos_discover")).toEqual(["shop"]);
    expect(opens("repo_hygiene_run")).toEqual(["shop"]);
  } finally { store.stop(); }
});

it("a project that became active before the connection was live is opened when it is", async () => {
  const { store, opens } = watched();
  const t = new StartTransport([{ ok: true }]);
  try {
    await store.start(t);
    t.sink!({ kind: "tammad.connection", state: "disconnected", reason: "starting" });
    replay(store, t, [registered("1", "shop")]);
    expect(opens("project_repos_discover")).toEqual([]);
    t.sink!({ kind: "tammad.connection", state: "connected" });
    store.flushNow();
    expect(opens("project_repos_discover")).toEqual(["shop"]);
    // A full reconnect keeps the projects it knew until the history arrives.
    const again = new StartTransport([{ ok: true }]);
    await store.reconnect(again);
    expect(opens("project_repos_discover")).toEqual(["shop"]);
  } finally { store.stop(); }
});

it("a history that removes the first project opens the one left active", async () => {
  const { store, opens } = watched();
  const t = new StartTransport([{ ok: true }]);
  try {
    await store.start(t);
    replay(store, t, [registered("1", "old")]);
    replay(store, t, [registered("2", "shop"), event("3", "PROJECT.REGISTRATION.REMOVED", { projectId: "old" })], false);
    expect(store.state.activeProjectId).toBe("shop");
    expect(opens("project_repos_discover")).toEqual(["old", "shop"]);
  } finally { store.stop(); }
});

it("selecting another project opens it every time, and leaves the startup rule alone", async () => {
  const { store, opens } = watched();
  const t = new StartTransport([{ ok: true }]);
  try {
    await store.start(t);
    replay(store, t, [registered("1", "shop"), registered("2", "docs")]);
    store.selectProject("docs");
    store.selectProject("shop");
    replay(store, t, [registered("3", "docs")], false);
    expect(opens("project_repos_discover")).toEqual(["shop", "docs", "shop"]);
  } finally { store.stop(); }
});
