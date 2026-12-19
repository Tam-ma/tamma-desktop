import { describe, expect, it } from "vitest";
import type { MessageItem, OrcItem } from "../ipc/types";
import { approvalRowId, chatCardRows, placeCards, rowAwaitsPerson, waitingRows } from "./chat-cards";

const msg = (id: string, at: number): MessageItem => ({ kind: "message", role: "orc", id, text: id, at, author: "Tamma", streaming: false });
const run = (runId: string, startedAtMs: number, waitingForYou = false, updatedAtMs = startedAtMs) => ({ runId, startedAtMs, updatedAtMs, waitingForYou });
const none = { requirements: [], devruns: [], approvals: [], callerInfo: [] };
const ids = (rows: readonly { id: string }[]) => rows.map((r) => r.id);

describe("live cards as rows of the main chat", () => {
  it("places every kind of card among the messages by when it happened", () => {
    const thread: OrcItem[] = [msg("m1", 10), msg("m2", 20), msg("m3", 30), msg("m4", 40)];
    const cards = chatCardRows({
      requirements: [run("req", 15)],
      devruns: [run("dev", 25)],
      approvals: [{ turnId: "t", requestId: "r", requestedAt: 35 }],
      callerInfo: [{ id: "n", at: 45 }],
    });
    expect(ids(placeCards(thread, cards))).toEqual([
      "m1", "card:requirements:req", "m2", "card:devrun:dev", "m3", "card:approval:t/r", "m4", "card:caller_info:n",
    ]);
  });

  it("never moves a thread row: a card goes before the first row that happened after it", () => {
    // A row out of time order (an older reply committed late) keeps its place.
    const thread: OrcItem[] = [msg("a", 10), msg("late", 5), msg("b", 30)];
    const cards = chatCardRows({ ...none, devruns: [run("dev", 20)] });
    expect(ids(placeCards(thread, cards))).toEqual(["a", "late", "card:devrun:dev", "b"]);
  });

  it("puts a card that happened after everything at the end, after the reply still streaming", () => {
    const streaming: MessageItem = { ...msg("live", 50), streaming: true };
    const cards = chatCardRows({ ...none, approvals: [{ turnId: "t", requestId: "r", requestedAt: 60 }] });
    expect(ids(placeCards([msg("m1", 10), streaming], cards))).toEqual(["m1", "live", "card:approval:t/r"]);
  });

  it("keeps cards of the same moment in the order given", () => {
    const cards = chatCardRows({ ...none, requirements: [run("x", 5)], devruns: [run("y", 5)] });
    expect(ids(placeCards([msg("m", 5)], cards))).toEqual(["m", "card:requirements:x", "card:devrun:y"]);
  });

  it("shows the cards of a project with no messages yet", () => {
    expect(ids(placeCards([], chatCardRows({ ...none, requirements: [run("req", 1)] })))).toEqual(["card:requirements:req"]);
  });

  it("uses when the agent asked, else when Desktop saw the ask, and keeps a card without either in place", () => {
    const asked = chatCardRows({ ...none, approvals: [{ turnId: "t", requestId: "a", requestedAt: 7, seenAt: 9 }] });
    expect(asked[0]!.at).toBe(7);
    const seen = chatCardRows({ ...none, approvals: [{ turnId: "t", requestId: "b", seenAt: 9 }] });
    expect(seen[0]!.at).toBe(9);
    const first = chatCardRows({ ...none, callerInfo: [{ id: "n" }] }, 100);
    const again = chatCardRows({ ...none, callerInfo: [{ id: "n" }] }, 500);
    expect(again[0]!.at).toBe(first[0]!.at);
    expect(first[0]!.at).toBe(100);
  });

  it("keeps another project's fallback times when one project's cards are built", () => {
    const a = chatCardRows({ ...none, callerInfo: [{ id: "a-notice" }] }, 100);
    // Building another project's rows (a project switch) must not forget the first card's time.
    chatCardRows({ ...none, callerInfo: [{ id: "b-notice" }] }, 200);
    const again = chatCardRows({ ...none, callerInfo: [{ id: "a-notice" }] }, 900);
    expect(again[0]!.at).toBe(a[0]!.at);
  });

  it("gives each card a stable id distinct from thread items", () => {
    expect(approvalRowId({ turnId: "t", requestId: "r" })).toBe("card:approval:t/r");
    const rows = chatCardRows({ ...none, requirements: [run("1", 1)], devruns: [run("1", 1)] });
    expect(new Set(ids(rows)).size).toBe(2);
  });
});

describe("the rows the chat brings into view", () => {
  it("reveals the pending question even when a progress note follows it, and stops after a reply", () => {
    const rows = [msg("old", 10), msg("question", 20), msg("note", 30)];
    expect(waitingRows(rows, [], undefined, "question")).toEqual([{ id: "question", since: 20 }]);
    expect(waitingRows(rows)).toEqual([]);
  });

  it("are the rows waiting on the person, oldest wait first, wherever they sit", () => {
    const cards = chatCardRows({ ...none, devruns: [run("dev", 15, true, 35)], requirements: [run("req", 12, true, 20)] });
    const rows = placeCards([msg("m1", 10), msg("m2", 40)], cards);
    expect(waitingRows(rows)).toEqual([{ id: "card:requirements:req", since: 20 }, { id: "card:devrun:dev", since: 35 }]);
    expect(rows.filter(rowAwaitsPerson).map((r) => r.id)).toEqual(["card:requirements:req", "card:devrun:dev"]);
  });

  it("include an arriving approval", () => {
    const rows = placeCards([msg("m1", 10)], chatCardRows({ ...none, approvals: [{ turnId: "t", requestId: "r", requestedAt: 20 }] }));
    expect(waitingRows(rows)).toEqual([{ id: "card:approval:t/r", since: 20 }]);
  });

  it("are none while no row waits", () => {
    const rows = placeCards([msg("m1", 10)], chatCardRows({ ...none, devruns: [run("dev", 5)] }));
    expect(waitingRows(rows)).toEqual([]);
  });
});
