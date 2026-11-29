import { describe, expect, it } from "vitest";

import { buildInboxVM } from "../src/surfaces/inbox";
import { demo } from "./support/app";
import { T0 } from "./support/doubles";

async function connected() {
  const app = await demo();
  await app.model.start();
  return app;
}

function vm(app: Awaited<ReturnType<typeof demo>>) {
  const ui = app.model.ui.get();
  return buildInboxVM({ cache: app.model.cache.get(), local: ui.cardStates, acknowledged: app.model.inbox.acknowledged, queue: ui.queue, nowMs: app.clock.now() });
}

describe("Inbox — Lawh & Task View decision cards", () => {
  it("renders the full anatomy from the synced cache, always-escalate first and distinct", async () => {
    const app = await connected();
    const inbox = vm(app);
    expect(inbox.pendingCount).toBe(3);
    const [first, ...rest] = inbox.cards;
    expect(first).toMatchObject({ id: "dec-force-push", heading: "⚠ ALWAYS-ESCALATE — DECISION REQUIRED", alwaysEscalate: { classLabel: "force-push", acknowledged: false }, bulkSelectable: false });
    const review = rest.find((c) => c.id === "dec-review-r44")!;
    expect(review).toMatchObject({ heading: "⚑ DECISION REQUIRED", sourceLabel: "Task View approval", whyLine: "dial 82: Review documents require human acceptance", chips: ["2 blocking", "1 advisory", "rev 3"], bulkSelectable: true });
    expect(review.controls.diff?.role).toBe("link");
    const lawh = rest.find((c) => c.id === "dec-lawh-naming")!;
    expect(lawh.sourceLabel).toBe("Lawh decision");
    expect(lawh.controls.approve).toBeNull();
    expect(lawh.controls.votes.map((v) => v.label)).toEqual(['Vote "Plain and short" on Release notes tone', 'Vote "Narrative" on Release notes tone']);
  });

  it("approve executes as an idempotent CAS command and renders the daemon's receipt", async () => {
    const app = await connected();
    const result = await app.model.inbox.respond("dec-review-r44", { action: "approve" });
    expect(result).toMatchObject({ kind: "receipt", receipt: { status: "applied" } });
    const card = vm(app).cards.find((c) => c.id === "dec-review-r44")!;
    expect(card.status).toBe("applied");
    expect(card.notice?.text).toMatch(/^Applied — receipt rcpt-\d{4}$/);
    expect(card.controls.approve?.disabled).toBe(true);
  });

  it("CAS conflict: first authorized completion wins and the card says so honestly", async () => {
    const app = await connected();
    app.host.resolveElsewhere("dec-review-r44", "desktop"); // desktop decided at 14:02 UTC, phone has a stale revision
    const result = await app.model.inbox.respond("dec-review-r44", { action: "approve" });
    expect(result).toMatchObject({ kind: "receipt", receipt: { status: "conflict" } });
    const card = vm(app).cards.find((c) => c.id === "dec-review-r44")!;
    expect(card.status).toBe("resolved-elsewhere");
    expect(card.notice).toEqual({ role: "alert", text: "already decided by desktop at 14:02" });
    expect(new Date(T0).toISOString()).toContain("14:02");
  });

  it("always-escalate floor actions need an explicit acknowledgement before any command is sent", async () => {
    const app = await connected();
    const before = app.host.executions.size;
    const card = vm(app).cards.find((c) => c.id === "dec-force-push")!;
    expect(card.controls.approve?.disabledReason).toBe("acknowledge the force-push floor action first");
    expect(await app.model.inbox.respond("dec-force-push", { action: "approve" })).toEqual({ kind: "ack-required", actionClass: "force-push" });
    expect(app.host.executions.size).toBe(before);
    app.model.inbox.acknowledge("dec-force-push");
    expect(vm(app).cards.find((c) => c.id === "dec-force-push")!.controls.acknowledge?.checked).toBe(true);
    expect(await app.model.inbox.respond("dec-force-push", { action: "approve" })).toMatchObject({ kind: "receipt", receipt: { status: "applied" } });
  });

  it("bulk approve skips always-escalate cards and Lawh votes with a reason", async () => {
    const app = await connected();
    expect(vm(app).bulkApprove).toBeNull(); // only one routine approve/reject card: no bulk control
    const { results, skipped } = await app.model.inbox.bulkApprove(["dec-force-push", "dec-lawh-naming", "dec-review-r44"]);
    expect(skipped).toEqual([
      { id: "dec-force-push", reason: "always-escalate — decide individually" },
      { id: "dec-lawh-naming", reason: "a Lawh vote needs an explicit choice" },
    ]);
    expect(results.get("dec-review-r44")).toMatchObject({ kind: "receipt" });
  });

  it("Lawh votes must name a real option", async () => {
    const app = await connected();
    expect(await app.model.inbox.respond("dec-lawh-naming", { action: "vote", optionId: "opt-nope" })).toEqual({ kind: "invalid-option" });
    expect(await app.model.inbox.respond("dec-lawh-naming", { action: "vote", optionId: "opt-plain" })).toMatchObject({ kind: "receipt", receipt: { status: "applied" } });
    expect(app.host.state.decisions.find((d) => d.id === "dec-lawh-naming")!.resolution?.verdict).toBe("vote:opt-plain");
  });

  it("offline: a verdict queues on the phone (queued-local), never optimistic", async () => {
    const app = await connected();
    await app.setReachable(false);
    const result = await app.model.inbox.respond("dec-review-r44", { action: "reject", note: "needs tests" });
    expect(result.kind).toBe("queued");
    const card = vm(app).cards.find((c) => c.id === "dec-review-r44")!;
    expect(card).toMatchObject({ status: "queued", notice: { role: "status", text: "On your phone — will send when connected" } });
    expect(app.host.state.decisions.find((d) => d.id === "dec-review-r44")!.status).toBe("pending");
  });

  it("shows an honest, contextual empty state", async () => {
    const app = await connected();
    const empty = buildInboxVM({ cache: { ...app.model.cache.get(), decisions: [] }, local: new Map(), acknowledged: new Set(), queue: [], nowMs: T0 });
    expect(empty.emptyState).toBe("Nothing needs you — 1 workflow running");
  });
});
