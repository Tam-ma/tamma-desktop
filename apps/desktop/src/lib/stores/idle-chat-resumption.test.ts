import { afterEach, expect, it, vi } from "vitest";
import { streamToOrcItems } from "./chat-stream";
import { DaemonStore } from "./daemon.svelte";

afterEach(() => vi.useRealTimers());

it("wakes the idle approval watcher as soon as the person sends another chat message", async () => {
  vi.useFakeTimers();
  const store = new DaemonStore();
  store.state.activeProjectId = "docs";
  let active = false;
  vi.spyOn(store, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected host command");
    switch (args.op.op) {
      case "provider_turn_list": return { turns: active ? [{ turn_id: "current", status: "running", workflow_id: "orc-docs", project_id: "docs" }] : [] };
      case "provider_turn_events": return { next_after_seq: 1, events: [{ seq: 1, event: { type: "text_delta", text: "Reviewing" } }] };
      case "orc_chat": return { reply: "Message received" };
      default: throw new Error("Unexpected read");
    }
  });
  const stop = store.watchApprovals();
  try {
    await vi.advanceTimersByTimeAsync(0);
    expect(store.chatSessions).toEqual({});
    active = true;
    await expect(store.sendOrc("Review", "message")).resolves.toBe("Message received");
    await vi.advanceTimersByTimeAsync(0);
    expect(store.chatSessions["docs"]).toBe("current");
    expect(streamToOrcItems("docs", store.chatStreams["docs"]!)).toMatchObject([{ text: "Reviewing" }]);
  } finally { stop(); }
});
