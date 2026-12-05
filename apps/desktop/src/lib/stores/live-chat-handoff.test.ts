import { afterEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import { streamToOrcItems } from "./chat-stream";
import { DaemonStore } from "./daemon.svelte";

afterEach(() => vi.useRealTimers());

it.each(["buffered", "pruned"] as const)("handles a %s old turn while a chat send awaits the next turn", async outcome => {
  vi.useFakeTimers();
  const store = new DaemonStore();
  store.state.activeProjectId = "desk";
  let finish!: (reply: { reply: string }) => void;
  const chat = new Promise<{ reply: string }>(resolve => { finish = resolve; });
  let liveTurn = "first";
  const drained: string[] = [];
  vi.spyOn(store, "request").mockImplementation(async (_command, args) => {
    const { op } = args as { op: DaemonOp };
    if (op.op === "orc_chat") return chat;
    if (op.op === "provider_turn_list") return { turns: [{ status: "running", turn_id: liveTurn, workflow_id: "orc-desk", project_id: "desk" }] };
    if (op.op !== "provider_turn_events") throw new Error("Unexpected command: " + op.op);
    if (op.turn_id === "first" && op.after_seq) {
      drained.push(op.turn_id);
      if (outcome === "pruned") throw new Error("Turn pruned");
      return { next_after_seq: 3, events: [
        { seq: 2, event: { type: "net_caller_info", list: "warn", reason: "set_cookie", sites: 1 } },
        { seq: 3, event: { type: "text_delta", text: " verified" } },
      ] };
    }
    const events = op.turn_id === "first" ? [
      { seq: 1, event: { type: "text_delta", text: "Initial" } },
      { seq: 2, event: { type: "net_caller_info", list: "warn", reason: "set_cookie", sites: 1 } },
    ] : op.after_seq ? [] : [{ seq: 1, event: { type: "text_delta", text: "Next step" } }];
    return { next_after_seq: op.turn_id === "first" ? 2 : 1, events };
  });
  const reply = store.sendOrc("check");
  const stop = store.watchApprovals();
  try {
    await vi.advanceTimersByTimeAsync(0);
    expect(store.chatSessions["desk"]).toBe("first");
    liveTurn = "second";
    await vi.advanceTimersByTimeAsync(80);
    expect(drained).toEqual(["first"]);
    expect(store.callerInfo).toMatchObject([{ id: "first/2", projectId: "desk", sites: 1 }]);
    expect(streamToOrcItems("desk", store.chatStreams["desk"]!)).toMatchObject([
      { text: outcome === "buffered" ? "Initial verified" : "Initial" },
      { text: "Next step" },
    ]);
    store.dismissCallerInfo("first/2");
    expect(store.callerInfo).toEqual([]);
  } finally {
    stop();
    finish({ reply: "Done" });
    await reply;
  }
  expect(store.chatSessions).toEqual({});
  expect(store.chatStreams["desk"]).toBeUndefined();
});
