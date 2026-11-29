import { describe, expect, it } from "vitest";

import { DemoHost } from "../src/app/demoHost";
import { demoProjections } from "../src/app/fixtures";
import { COMMAND_KINDS, COMMAND_SPECS, type CommandReceipt, type SendOutcome } from "../src/commands/kinds";
import { HOLD_TTL_MS, RELAY_ERROR_MESSAGES, type HoldReceipt } from "../src/contracts/relay";
import { createUuidV7 } from "../src/core/uuidv7";
import { EXPIRED_NOT_DELIVERED, PromptQueueEngine, QUEUEABLE_KINDS, QueueStateError, type QueueItem, type QueueSink } from "../src/queue/engine";
import { canTransition, QUEUE_STATE_COPY, QUEUE_STATES, QUEUE_TRANSITIONS } from "@tamma/saqr-protocol/queue";
import { SerializedMemoryStorage } from "../src/queue/storage";
import { fakeClock, seededRandomBytes } from "./support/doubles";

async function setup(storage = new SerializedMemoryStorage()) {
  const clock = fakeClock();
  const newId = createUuidV7(clock.now, seededRandomBytes(3));
  const engine = await PromptQueueEngine.open({ storage, now: clock.now, newId, random: () => 0.5 });
  return { clock, engine, storage, newId };
}

const prompt = (text: string, threadId = "thread-retry") => ({
  kind: "orc.prompt" as const,
  payload: { threadId, text, mode: "queue" as const, source: "keyboard" as const },
  targetKey: `thread:${threadId}`,
});

function sink(respond: (item: QueueItem) => SendOutcome | Promise<SendOutcome>, route: () => "lan" | "tailscale" | "relay" | null = () => "lan"): QueueSink & { sent: QueueItem[] } {
  const sent: QueueItem[] = [];
  return {
    sent,
    route,
    async send(item) {
      sent.push(item);
      return respond(item);
    },
  };
}

const receipt = (item: QueueItem, status: "accepted" | "applied", receiptId = "r-1"): SendOutcome => ({
  kind: "receipt",
  receipt: { status, commandId: item.commandId, receiptId, at: 0 },
});

function hold(item: QueueItem, state: HoldReceipt["state"], deliveryAttempts = 0, reason: HoldReceipt["reason"] = null): HoldReceipt {
  return {
    t: "hold.receipt",
    dedupeKey: item.commandId,
    commandId: item.commandId,
    state,
    duplicate: false,
    forwarded: false,
    arrivedAt: 1,
    expiresAt: 1 + HOLD_TTL_MS,
    deliveredAt: null,
    expiredAt: state === "expired" ? 2 : null,
    reason,
    deliveryAttempts,
  };
}

describe("six-state taxonomy", () => {
  it("is exactly queued-local → sending → delivered → acked | failed | superseded", () => {
    expect(QUEUE_STATES).toEqual(["queued-local", "sending", "delivered", "acked", "failed", "superseded"]);
    expect(Object.keys(QUEUE_STATE_COPY).sort()).toEqual([...QUEUE_STATES].sort());
    expect(QUEUE_STATE_COPY["queued-local"]).toBe("On your phone — will send when connected");
    expect(QUEUE_STATE_COPY.superseded).toBe("Not sent — a newer prompt replaced it");
  });

  it("only allows the documented edges; acked and superseded are terminal", () => {
    expect(QUEUE_TRANSITIONS.acked).toEqual([]);
    expect(QUEUE_TRANSITIONS.superseded).toEqual([]);
    expect(canTransition("queued-local", "delivered")).toBe(false);
    expect(canTransition("delivered", "queued-local")).toBe(false);
    expect(canTransition("sending", "queued-local")).toBe(true);
    expect(canTransition("failed", "queued-local")).toBe(true);
  });

  it("pins QUEUEABLE_KINDS to COMMAND_SPECS and refuses live-only kinds", async () => {
    expect([...QUEUEABLE_KINDS].sort()).toEqual(COMMAND_KINDS.filter((k) => COMMAND_SPECS[k].queueable).sort());
    const { engine } = await setup();
    await expect(
      engine.enqueue({ kind: "policy.dial.set" as never, payload: { value: 90 } as never, targetKey: "policy" }),
    ).rejects.toThrow(/live connection/);
  });
});

describe("delivery", () => {
  it("walks queued-local → sending → acked with the receipt id and the route used", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("hello orc"));
    expect(item.state).toBe("queued-local");
    const s = sink((i) => receipt(i, "applied", "r-77"), () => "tailscale");
    const summary = await engine.drain(s);
    const done = engine.get(item.commandId)!;
    expect(summary).toMatchObject({ attempted: 1, acked: 1 });
    expect(done.state).toBe("acked");
    expect(done.receiptId).toBe("r-77");
    expect(done.lastRoute).toBe("tailscale");
    expect(done.history.map((h) => h.state)).toEqual(["queued-local", "sending", "acked"]);
  });

  it("delivered (accepted) then a late applied receipt → acked", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("p"));
    await engine.drain(sink((i) => receipt(i, "accepted")));
    expect(engine.get(item.commandId)!.state).toBe("delivered");
    await engine.applyReceipt({ status: "applied", commandId: item.commandId, receiptId: "r-2", at: 1 });
    expect(engine.get(item.commandId)!.state).toBe("acked");
  });

  it("replays oldest-first and stops on the first unreachable so order is preserved", async () => {
    const { engine, clock } = await setup();
    const a = await engine.enqueue(prompt("first"));
    const b = await engine.enqueue(prompt("second"));
    const s = sink(() => ({ kind: "unreachable", reason: "LAN lost" }));
    const summary = await engine.drain(s);
    expect(summary.stoppedOnUnreachable).toBe(true);
    expect(s.sent.map((i) => i.commandId)).toEqual([a.commandId]);
    const after = engine.get(a.commandId)!;
    expect(after.state).toBe("queued-local");
    expect(after.nextAttemptAt).toBe(clock.now() + 750); // backoff attempt 1, random 0.5 → 500 + 250
    // Retry window not reached: nothing is sent and b never overtakes a.
    const s2 = sink((i) => receipt(i, "applied"));
    await engine.drain(s2);
    expect(s2.sent).toEqual([]);
    clock.advance(1_000);
    await engine.drain(s2);
    expect(s2.sent.map((i) => i.commandId)).toEqual([a.commandId, b.commandId]);
  });

  it("retries reuse the same command id; the host executes it once (at-most-once)", async () => {
    const { engine, clock } = await setup();
    const host = new DemoHost(demoProjections(clock.now()), clock.now);
    const item = await engine.enqueue(prompt("only once"));
    let dropReply = true;
    const s = sink(async (i) => {
      const out = await host.send({ v: 1, commandId: i.commandId, kind: i.kind, hostId: "h".repeat(16), deviceId: "d".repeat(8), issuedAt: 0, expectedRevision: null, surface: "mobile", payload: i.payload });
      if (dropReply) {
        dropReply = false;
        return { kind: "unreachable", reason: "reply lost" }; // host executed, the ack was lost
      }
      return out;
    });
    await engine.drain(s);
    clock.advance(10_000);
    await engine.drain(s);
    expect(s.sent.map((i) => i.commandId)).toEqual([item.commandId, item.commandId]);
    expect(host.executions.get(item.commandId)).toBe(1);
    expect(engine.get(item.commandId)!.state).toBe("acked");
  });

  it("a conflict lands failed with the daemon's reason verbatim — never a silent drop", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue({
      kind: "decision.respond",
      payload: { decisionId: "d1", response: { action: "approve" }, acknowledgedAlwaysEscalate: false },
      targetKey: "decision:d1",
      expectedRevision: 3,
    });
    const conflict: CommandReceipt = { status: "conflict", commandId: item.commandId, receiptId: "r-9", at: 5, reason: "already decided by desktop", resolvedBy: { surface: "desktop", at: 4 } };
    await engine.drain(sink(() => ({ kind: "receipt", receipt: conflict })));
    const failed = engine.get(item.commandId)!;
    expect(failed.state).toBe("failed");
    expect(failed.failure).toEqual({ code: "conflict", reason: "already decided by desktop", retryable: false, conflict: { by: "desktop", at: 4 } });
    await expect(engine.retry(item.commandId)).rejects.toBeInstanceOf(QueueStateError);
  });
});

describe("durability", () => {
  it("survives process death between enqueue and replay", async () => {
    const storage = new SerializedMemoryStorage();
    const first = await setup(storage);
    const item = await first.engine.enqueue(prompt("written before the app was killed"));
    // "kill" the process: drop the engine, reopen from the same persisted bytes.
    const second = await setup(storage);
    expect(second.engine.get(item.commandId)).toMatchObject({ state: "queued-local", commandId: item.commandId });
    await second.engine.drain(sink((i) => receipt(i, "applied")));
    expect(second.engine.get(item.commandId)!.state).toBe("acked");
  });

  it("an item caught mid-send by a crash returns to queued-local with the same id", async () => {
    const storage = new SerializedMemoryStorage();
    const first = await setup(storage);
    const item = await first.engine.enqueue(prompt("in flight"));
    void first.engine.drain(sink(() => new Promise<SendOutcome>(() => {}))); // never answers
    await Promise.resolve();
    await Promise.resolve();
    expect(JSON.parse(storage.raw!)[0].state).toBe("sending");
    const second = await setup(storage);
    const recovered = second.engine.get(item.commandId)!;
    expect(recovered.state).toBe("queued-local");
    expect(recovered.attempts).toBe(1);
  });
});

describe("edit, replace, supersede, delete", () => {
  it("edits in place only before any send attempt", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("draft"));
    const edited = await engine.edit(item.commandId, { threadId: "thread-retry", text: "final", mode: "queue", source: "keyboard" });
    expect(edited.commandId).toBe(item.commandId);
    expect((edited.payload as { text: string }).text).toBe("final");
    await engine.drain(sink(() => ({ kind: "unreachable", reason: "down" })));
    const attempted = engine.get(item.commandId)!;
    expect(engine.notEditableReason(attempted)).toMatch(/may already be on the workstation/);
    await expect(engine.edit(item.commandId, edited.payload)).rejects.toThrow(/may already be on the workstation/);
  });

  it("replace supersedes the old item and the new one keeps its queue position", async () => {
    const { engine } = await setup();
    const a = await engine.enqueue(prompt("a"));
    const b = await engine.enqueue(prompt("b"));
    const a2 = await engine.replace(a.commandId, { threadId: "thread-retry", text: "a (fixed)", mode: "queue", source: "keyboard" });
    expect(engine.get(a.commandId)).toMatchObject({ state: "superseded", supersededBy: a2.commandId });
    expect(a2.commandId).not.toBe(a.commandId);
    const s = sink((i) => receipt(i, "applied"));
    await engine.drain(s);
    expect(s.sent.map((i) => (i.payload as { text: string }).text)).toEqual(["a (fixed)", "b"]);
    expect(engine.get(b.commandId)!.state).toBe("acked");
  });

  it("detects superseded latest-wins kinds (a newer verdict for the same decision)", async () => {
    const { engine } = await setup();
    const base = { kind: "decision.respond" as const, targetKey: "decision:d1", expectedRevision: 1 };
    const first = await engine.enqueue({ ...base, payload: { decisionId: "d1", response: { action: "approve" }, acknowledgedAlwaysEscalate: false } });
    const second = await engine.enqueue({ ...base, payload: { decisionId: "d1", response: { action: "reject", note: "no" }, acknowledgedAlwaysEscalate: false } });
    expect(engine.get(first.commandId)).toMatchObject({ state: "superseded", supersededBy: second.commandId });
    // additive kinds (orc prompts) never supersede each other
    const p1 = await engine.enqueue(prompt("one"));
    await engine.enqueue(prompt("two"));
    expect(engine.get(p1.commandId)!.state).toBe("queued-local");
  });

  it("deletion is local-only and always offered except while a send is in flight", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("bye"));
    let release!: (o: SendOutcome) => void;
    const draining = engine.drain(sink(() => new Promise<SendOutcome>((r) => (release = r))));
    await Promise.resolve();
    await Promise.resolve();
    await expect(engine.remove(item.commandId)).rejects.toThrow(/in flight/);
    release({ kind: "unreachable", reason: "down" });
    await draining;
    await engine.remove(item.commandId);
    expect(engine.get(item.commandId)).toBeUndefined();
  });
});

describe("relay hold folding and expiry", () => {
  it("a relay hold keeps the item `sending` (held) and is not re-sent; relay delivery → delivered", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("held"));
    const s = sink((i) => ({ kind: "held", hold: hold(i, "held") }), () => "relay");
    const summary = await engine.drain(s);
    expect(summary.held).toBe(1);
    expect(engine.get(item.commandId)).toMatchObject({ state: "sending", relayHold: { state: "held" } });
    await engine.drain(s);
    expect(s.sent).toHaveLength(1);
    await engine.applyHoldStates([{ ...hold(engine.get(item.commandId)!, "delivered"), frameType: "prompt" }]);
    expect(engine.get(item.commandId)!.state).toBe("delivered");
  });

  it("relay TTL expiry with no delivery attempt → failed: expired — not delivered", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("too late"));
    await engine.drain(sink((i) => ({ kind: "held", hold: hold(i, "held") }), () => "relay"));
    await engine.applyHoldReceipt(hold(item, "expired", 0));
    const failed = engine.get(item.commandId)!;
    expect(failed.state).toBe("failed");
    expect(failed.failure).toMatchObject({ code: "expired-not-delivered", reason: EXPIRED_NOT_DELIVERED, retryable: true });
    expect(`failed: ${failed.failure!.reason}`).toBe("failed: expired — not delivered");
  });

  it("expiry after the relay did send it is reported as unconfirmed, not 'not delivered'", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("maybe"));
    await engine.drain(sink((i) => ({ kind: "held", hold: hold(i, "held") }), () => "relay"));
    await engine.applyHoldReceipt(hold(item, "expired", 2));
    expect(engine.get(item.commandId)!.failure).toMatchObject({ code: "delivery-unconfirmed", reason: RELAY_ERROR_MESSAGES.DELIVERY_UNCONFIRMED });
  });

  it("a relay refusal carries the relay's own message", async () => {
    const { engine } = await setup();
    const item = await engine.enqueue(prompt("full"));
    await engine.drain(sink((i) => ({ kind: "held", hold: hold(i, "refused", 0, "QUEUE_FULL") }), () => "relay"));
    expect(engine.get(item.commandId)!.failure).toMatchObject({ code: "refused", reason: RELAY_ERROR_MESSAGES.QUEUE_FULL, retryable: true });
  });

  it("an item that never left the phone within the 24 h TTL fails as expired locally", async () => {
    const { engine, clock } = await setup();
    const item = await engine.enqueue(prompt("stale"));
    clock.advance(HOLD_TTL_MS);
    const s = sink((i) => receipt(i, "applied"));
    await engine.drain(s);
    expect(s.sent).toEqual([]);
    expect(engine.get(item.commandId)!.failure?.reason).toBe(EXPIRED_NOT_DELIVERED);
    // explicit retry is allowed and keeps the same command id
    const retried = await engine.retry(item.commandId);
    expect(retried).toMatchObject({ state: "queued-local", commandId: item.commandId });
    await engine.drain(s);
    expect(engine.get(item.commandId)!.state).toBe("acked");
  });
});
