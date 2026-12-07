import { expect, it } from "vitest";
import { normalizeTurnPage } from "./provider-setup";

it.each([
  { input: "  readable\ntext", summary: "readable text", detail: "  readable\ntext" },
  { input: { command: "echo", args: ["hello", 4, "world"], folder: "notes", count: 2, preview: false, empty: "", optional: null, nested: {} },
    summary: "echo", detail: "echo hello world\n\nfolder: notes\ncount: 2\npreview: false" },
  { input: { command: "pwd", args: [] }, summary: "pwd", detail: "pwd" },
  { input: { path: "draft.txt" }, summary: "draft.txt", detail: "draft.txt" },
  { input: { query: "word", count: 2 }, summary: "word", detail: '{\n  "query": "word",\n  "count": 2\n}' },
  { input: [1, 2], summary: "[1,2]", detail: "[\n  1,\n  2\n]" },
  { input: null, summary: "null", detail: "null" },
])("preserves the approval detail and the timeline summary for $input", ({ input, summary, detail }) => {
  const page = normalizeTurnPage({
    turn_id: "current",
    pending_approvals: [{ request: { request_id: "review", tool_name: "fixture", input } }],
    events: [{ seq: 3, event: { type: "tool_call_started", call_id: "call", name: "fixture", input } }],
  });
  expect(page.approvals).toEqual([{ turnId: "current", requestId: "review", toolName: "fixture", summary, detail, expiresAt: null }]);
  expect(page.events).toEqual([{ seq: 3, type: "tool_call_started", text: null, callId: "call", toolName: "fixture", toolSummary: summary }]);
});

it("keeps a block-list notice separate from a later warning in the same turn", () => {
  const events = ["block", "warn"].map((list, i) => ({ seq: i + 1, event: { type: "net_caller_info", list, reason: "review", sites: i + 2 } }));
  expect(normalizeTurnPage({ events }).events.map(e => e.netCallerInfo)).toEqual([
    { list: "block", reason: "review", sites: 2 }, { list: "warn", reason: "review", sites: 3 },
  ]);
});
