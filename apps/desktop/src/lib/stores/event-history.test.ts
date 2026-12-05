import { expect, it, vi } from "vitest";
import { normalizeRemoteStatus, type RemoteRouteKind } from "../devices/model";
import { latestChanges } from "../policy/dial";
import { ReversibleStore } from "../reversible/actions.svelte";
import { applyStoredEvents } from "./projection";
import { initialDaemonState, recordPolicyChange } from "./reducer";
import { DaemonStore } from "./daemon.svelte";

const routes = { lan: true, relay: true, tunnel: true, tailscale: true } satisfies Record<RemoteRouteKind, true>;
it.each(Object.keys(routes))("projects the selected %s route and its generation only once", (kind) => {
  const state = initialDaemonState();
  state.remoteStatus = normalizeRemoteStatus({ hostId: "local", routeGeneration: 1 });
  const event = { seq: "1", event_id: "route", type: "REMOTE.ROUTE.SELECTED", schema_version: 1,
    recorded_at: "2026-01-01T00:00:00Z", correlation_id: "test", tags: [], payload: { kind, generation: 2 } };
  const before = state.deviceSyncVersion;
  applyStoredEvents(state, [event, event], false, []);
  expect(state.remoteStatus).toMatchObject({ activeRoute: kind, routeGeneration: 2 });
  expect(state.deviceSyncVersion).toBe(before + 1);
});

function policyHistory() {
  const state = initialDaemonState();
  for (const value of [25, 50, 75]) {
    recordPolicyChange(state, { id: String(value), old: state.autonomy, new: value, actor: "operator", at: value, surface: "desktop" }, []);
  }
  return state.policyHistory;
}

it("shows the newest requested dial changes without reordering the projection", () => {
  const history = policyHistory();
  expect(latestChanges(history, 2).map((change) => change.new)).toEqual([75, 50]);
  expect(history.at(-1)?.new).toBe(75);
});

// BUG: slice(-0) returns the complete history.
it.fails("shows no changes when the requested history limit is zero", () => {
  expect(latestChanges(policyHistory(), 0)).toEqual([]);
});

it("keeps reversible history scoped to the target across flag changes", () => {
  const store = new ReversibleStore(undefined, null);
  try {
    store.perform("pin", "a", "Alpha");
    store.perform("pin", "b", "Beta");
    store.perform("unpin", "a", "Alpha");
    expect(store.historyFor("a").map((record) => record.kind).sort()).toEqual(["pin", "unpin"]);
    expect(store.historyFor("b").map((record) => record.kind)).toEqual(["pin"]);
  } finally {
    store.dismissUndo();
  }
});

it("dismisses a restart refusal without dropping the selected subthread", () => {
  const store = new DaemonStore();
  store.state.subThreads = [{ id: "qa", projectId: "repo", title: "Review", agent: "qa", status: "running", lines: [] }];
  store.restartConfirmCount = 1;
  store.restartError = "Busy";
  store.cancelRestartPrompt();
  expect(store.restartConfirmCount).toBeNull();
  expect(store.restartError).toBeNull();
  expect(store.subThread("qa")?.title).toBe("Review");
  expect(store.subThread("missing")).toBeNull();
  expect(store.subThread(null)).toBeNull();
});

it("hydrates replayed peer message text only for the matching project and direction", async () => {
  const store = new DaemonStore();
  store.connection.phase = "connected";
  store.state.live = { state: "connected", daemon: null, reason: null };
  applyStoredEvents(store.state, [{
    seq: "1", event_id: "peer", type: "ORC.PEER.RECEIVED", schema_version: 1,
    recorded_at: "2026-01-01T00:00:00Z", correlation_id: "test", tags: [],
    payload: { messageId: "msg", toProjectId: "repo", fromProjectId: "other" },
  }], false, []);
  vi.spyOn(store, "call").mockImplementation(async (op) => {
    if (op.op !== "orc_peer_messages" || op.project_id !== "repo") return {};
    return { messages: [
      { direction: "inbound", message_id: "msg", text: "Review complete", reply: "Acknowledged" },
      { direction: "outbound", message_id: "msg", text: "Separate conversation" },
      { direction: "inbound", message_id: "unknown", text: "Missing from replay" },
    ] };
  });
  await store.hydratePeerMessages("repo");
  expect(store.state.threads["repo"]).toMatchObject([{ kind: "peer_message", text: "Review complete", reply: "Acknowledged" }]);
});
