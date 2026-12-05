import { expect, it } from "vitest";
import { appendChatTurnEvents, settleCommittedTurn, streamToOrcItems } from "./chat-stream";

it("updates a repeated tool start in place and settles it by ID across turn pages", () => {
  const first = appendChatTurnEvents(undefined, "first", 3, [
    { type: "tool_call_started", seq: 1, callId: "read", toolName: "Read", text: null },
    { type: "tool_call_started", seq: 2, callId: "read", toolSummary: "configuration", text: null },
    { type: "tool_call_started", seq: 3, callId: "list", toolName: "List", text: null },
  ], 10);
  const second = appendChatTurnEvents(first, "second", 2, [
    { type: "tool_call_completed", callId: "read", seq: 1, text: null },
    { type: "tool_call_completed", isError: true, seq: 2, text: null },
  ], 20);
  expect(streamToOrcItems("project", second)).toMatchObject([
    { kind: "activity", label: "Read · configuration", at: 10 }, { kind: "activity", label: expect.stringContaining("List") },
  ]);
  expect(second.segments?.map(s => s.kind === "tool" && s.status)).toEqual(["done", "error"]);
  expect(first.segments?.map(s => s.kind === "tool" && s.status)).toEqual(["running", "running"]);
});

it("keeps a newer turn streaming when an older committed message arrives", () => {
  const first = appendChatTurnEvents(undefined, "first", 3, [
    { type: "text_delta", seq: 1, text: "Looking" }, { type: "tool_call_started", seq: 2, text: null },
    { type: "text_delta", seq: 3, text: "Found" },
  ], 1);
  const second = appendChatTurnEvents(first, "second", 1, [{ type: "text_delta", seq: 1, text: "Continuing" }], 2);
  const { preserve, next } = settleCommittedTurn("project", second, "second", "Found");
  expect(preserve).toMatchObject([{ kind: "message", text: "Looking", streaming: false }, { kind: "activity", label: "Tool" }]);
  expect(next).toMatchObject({ turn: "second", text: "Continuing", after: 1 });
  expect(streamToOrcItems("project", next)).toMatchObject([{ kind: "message", text: "Continuing", streaming: true }]);
});

it("keeps an active turn for an unrelated commit and settles matching prose across its tool boundary", () => {
  const stream = appendChatTurnEvents({ turn: "first", after: 1, text: "Looking" }, "first", 3, [
    { type: "tool_call_started", seq: 2, text: null }, { type: "text_delta", seq: 3, text: "Found" },
  ], 5);
  expect(settleCommittedTurn("project", stream, "first", "Other")).toEqual({ preserve: [], next: stream });
  const settled = settleCommittedTurn("project", stream, "first", "Looking\nFound");
  expect(settled.next).toBeUndefined();
  expect(settled.preserve).toMatchObject([{ text: "Looking", at: 5 }, { label: "Tool", at: 5 }]);
});

// BUG: a completion with an unknown call ID marks the most recent unrelated tool as finished.
it.fails("leaves the active tool running when a completion names a different tool call", () => {
  const stream = appendChatTurnEvents(undefined, "turn", 2, [
    { type: "tool_call_started", seq: 1, callId: "active", toolName: "List", text: null },
    { type: "tool_call_completed", seq: 2, callId: "unrelated", text: null },
  ], 1);
  expect(streamToOrcItems("project", stream)).toMatchObject([{ label: "List…" }]);
});
