import { expect, it } from "vitest";
import { StartTransport } from "../../test/fixtures/start-transport";
import { appendChatTurnEvents, streamToOrcItems } from "./chat-stream";
import { DaemonStore } from "./daemon.svelte";

it("inserts a settled turn once before the durable reply and keeps the next turn live", async () => {
  const store = new DaemonStore();
  const transport = new StartTransport([{ ok: true }]);
  await store.start(transport);
  try {
    const first = appendChatTurnEvents(undefined, "first", 3, [
      { type: "text_delta", seq: 1, text: "Checking" }, { type: "tool_call_started", seq: 2, callId: "check", toolName: "Read", text: null },
      { type: "text_delta", seq: 3, text: "Finished" },
    ], 1);
    store.chatStreams["project"] = appendChatTurnEvents(first, "next", 1, [{ type: "text_delta", seq: 1, text: "Starting again" }], 2);
    store.chatSessions["project"] = "next";
    store.state.threads["project"] = streamToOrcItems("project", first).slice(0, 1);
    function commit(seq: string, text: string) {
      transport.sink!({ kind: "tammad.events", reset: false, highWater: seq, events: [{
        seq, event_id: "message-" + seq, type: "ORC.MESSAGE.APPENDED", payload: { projectId: "project", text },
        correlation_id: "", tags: [], schema_version: 1, recorded_at: "2026-01-01T00:00:00Z",
      }] });
      store.flushNow();
    }
    commit("1", "Finished");
    expect(store.state.threads["project"]).toMatchObject([
      { text: "Checking" }, { kind: "activity", label: "Read" }, { kind: "message", text: "Finished" },
    ]);
    expect(streamToOrcItems("project", store.chatStreams["project"])).toMatchObject([{ text: "Starting again", streaming: true }]);
    commit("2", "Starting again");
    expect(store.state.threads["project"].at(-1)).toMatchObject({ text: "Starting again", streaming: false });
    expect(store.chatStreams["project"]).toBeUndefined();
  } finally { store.stop(); }
});

it("selects the newest diff for the active project independently of replay order", () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "one";
  store.state.diffs = [
    { id: "other", projectId: "two", at: 90 }, { id: "middle", projectId: "one", at: 2 },
    { id: "latest", projectId: "one", at: 4 }, { id: "older", projectId: "one", at: 1 },
  ].map(row => ({ ...row, label: row.id, scope: "turn", files: [] }));
  expect(store.activeDiff?.id).toBe("latest");
  store.state.activeProjectId = "empty";
  expect(store.activeDiff).toBeNull();
});
