import { describe, expect, it } from "vitest";
import type { OrcItem, StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState } from "./reducer";

let seq = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `e-${seq}`,
    type,
    schema_version: 1,
    recorded_at: new Date(Date.UTC(2026, 11, 8, 10, 0, seq)).toISOString(),
    correlation_id: `c-${seq}`,
    payload,
    tags: [],
  };
}

const said = (text: string, author = "orc") => ev("ORC.MESSAGE.APPENDED", { projectId: "shop", text, author, messageId: `m-${text}` });
const ids = (thread: OrcItem[] | undefined) =>
  (thread ?? []).map((r) => (r.kind === "message" ? `msg:${r.text}` : `card:${r.id}`));

describe("the start card in the chat timeline", () => {
  it("posts below the latest message, and moves below newer messages when it is approved and starts", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      said("Here is the plan."),
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p1", tool: "workflow.start", flowKind: "adl.issue-to-pr" }),
    ], true, []);
    expect(ids(state.threads["shop"])).toEqual(["msg:Here is the plan.", "card:p1"]);

    // The conversation goes on while the card waits; then the person approves and work starts.
    applyStoredEvents(state, [
      said("Approve when ready.", "you"),
      said("Waiting for your OK."),
      ev("ORC.TOOL.COMPLETED", { projectId: "shop", proposalId: "p1", tool: "workflow.start", workflowId: "wf-1" }),
    ], false, []);
    const thread = state.threads["shop"] ?? [];
    expect(ids(thread)).toEqual(["msg:Here is the plan.", "msg:Approve when ready.", "msg:Waiting for your OK.", "card:p1"]);
    const card = thread.at(-1);
    expect(card).toMatchObject({ kind: "activity", id: "p1", proposalId: null, label: "Tamma started work", runId: "wf-1" });
    // One card, never a copy left where it was first posted.
    expect(thread.filter((r) => r.id === "p1")).toHaveLength(1);
  });

  it("stays below Tamma's reply in the daemon's real order, and replays to the same timeline", () => {
    // The daemon records the card inside the turn, before the reply that asks about it.
    const events = [
      said("Please build GRID-112.", "you"),
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p3", tool: "workflow.start", flowKind: "adl.issue-to-pr" }),
      said("Before the GRID-112 work can start, I need your OK. Can it use both?"),
    ];
    const live = initialDaemonState();
    applyStoredEvents(live, events, false, []);
    expect(ids(live.threads["shop"])).toEqual([
      "msg:Please build GRID-112.",
      "msg:Before the GRID-112 work can start, I need your OK. Can it use both?",
      "card:p3",
    ]);
    // Follow-up messages while it waits stay above it.
    const more = [said("Yes, go ahead and do it now.", "you"), said("Starting.")];
    applyStoredEvents(live, more, false, []);
    expect(ids(live.threads["shop"]).at(-1)).toBe("card:p3");
    // Approved: it reads "Tamma started work" below the latest message, once.
    const started = ev("ORC.TOOL.COMPLETED", { projectId: "shop", proposalId: "p3", tool: "workflow.start", workflowId: "wf-3" });
    applyStoredEvents(live, [started], false, []);
    const expected = [
      "msg:Please build GRID-112.",
      "msg:Before the GRID-112 work can start, I need your OK. Can it use both?",
      "msg:Yes, go ahead and do it now.",
      "msg:Starting.",
      "card:p3",
    ];
    expect(ids(live.threads["shop"])).toEqual(expected);
    expect(live.threads["shop"]?.at(-1)).toMatchObject({ proposalId: null, label: "Tamma started work" });

    // A reload replays the same events: the same timeline, no copies.
    const all = [...events, ...more, started];
    const reloaded = initialDaemonState();
    applyStoredEvents(reloaded, all, true, []);
    expect(ids(reloaded.threads["shop"])).toEqual(expected);
    applyStoredEvents(reloaded, all, true, []);
    expect(ids(reloaded.threads["shop"])).toEqual(expected);
  });

  it("moves a dismissed card below the latest message too", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p2", tool: "workflow.start" }),
      said("Anything else?"),
      ev("ORC.START.DISMISSED", { projectId: "shop", proposalId: "p2" }),
    ], true, []);
    const thread = state.threads["shop"] ?? [];
    expect(ids(thread)).toEqual(["msg:Anything else?", "card:p2"]);
    expect(thread.at(-1)).toMatchObject({ proposalId: null });
  });
});
