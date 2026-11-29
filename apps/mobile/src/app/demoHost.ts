/**
 * In-process daemon emulator for demo mode and the test suite. It implements
 * the host-side contracts the phone relies on: durable `command_receipts`
 * dedupe (a replayed command id returns the original receipt and never
 * executes twice), CAS on decision revisions (first authorized completion
 * wins), the Always-Escalate acknowledgement floor, and cursor/snapshot sync.
 *
 * It is not the daemon: it exists so the app runs and every flow is tested
 * hermetically without a workstation, Xcode or an Android SDK.
 */

import type { CommandChannel } from "../commands/client";
import type { CommandEnvelope, CommandPayloads, CommandReceipt, SendOutcome } from "../commands/kinds";
import { AUTONOMY_DIAL } from "../contracts/governance";
import type { HunkPage, Projections, ProjectionDelta, SurfaceKind, SyncResponse } from "../contracts/model";
import type { SyncChannel } from "../sync/syncClient";
import type { HunkChannel } from "../surfaces/workflows";
import { demoHunks } from "./fixtures";

export const MAX_DELTAS_PER_SYNC = 128;

/** Hermes-safe deep copy of plain projection data. */
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;

export class DemoHost implements CommandChannel, SyncChannel, HunkChannel {
  online = true;
  readonly storeId: string;
  #state: Projections;
  #seq = 0;
  #log: ProjectionDelta[] = [];
  readonly #receipts = new Map<string, CommandReceipt>();
  /** commandId → number of times it actually executed (at-most-once probe). */
  readonly executions = new Map<string, number>();
  readonly #now: () => number;
  #receiptSeq = 0;

  constructor(seed: Projections, now: () => number, storeId = "store-demo-1") {
    this.#state = clone(seed);
    this.#now = now;
    this.storeId = storeId;
  }

  get state(): Projections {
    return this.#state;
  }

  get seq(): number {
    return this.#seq;
  }

  // -- CommandChannel -------------------------------------------------------

  async send(envelope: CommandEnvelope): Promise<SendOutcome> {
    if (!this.online) return { kind: "unreachable", reason: "workstation unreachable" };
    const prior = this.#receipts.get(envelope.commandId);
    if (prior) return { kind: "receipt", receipt: prior };
    const receipt = this.#execute(envelope);
    this.#receipts.set(envelope.commandId, receipt);
    return { kind: "receipt", receipt };
  }

  // -- SyncChannel ----------------------------------------------------------

  async fetch(request: { afterSeq: number | null; storeId: string | null; forceSnapshot: boolean }): Promise<SyncResponse> {
    if (!this.online) throw new Error("workstation unreachable");
    const gap = request.afterSeq === null ? Infinity : this.#seq - request.afterSeq;
    if (request.forceSnapshot || request.storeId !== this.storeId || request.afterSeq === null || gap > MAX_DELTAS_PER_SYNC) {
      return { storeId: this.storeId, mode: "snapshot", snapshot: clone(this.#state), highWater: this.#seq };
    }
    const after = request.afterSeq;
    return { storeId: this.storeId, mode: "delta", events: this.#log.filter((d) => d.seq > after), highWater: this.#seq };
  }

  // -- HunkChannel ----------------------------------------------------------

  async fetchHunks(request: { workflowId: string; turnId: string; fileId: string; cursor: string | null; maxBytes: number }): Promise<HunkPage> {
    if (!this.online) throw new Error("workstation unreachable");
    const all = demoHunks(request.fileId);
    const start = request.cursor === null ? 0 : Number(request.cursor);
    const hunks = all.slice(start, start + 1);
    const next = start + 1 < all.length ? String(start + 1) : null;
    return { fileId: request.fileId, hunks, nextCursor: next, bytes: JSON.stringify(hunks).length };
  }

  // -- Test / demo levers ---------------------------------------------------

  /** Another surface decides first (e.g. the desktop at 14:02). */
  resolveElsewhere(decisionId: string, by: SurfaceKind, verdict = "approved"): void {
    const d = this.#state.decisions.find((x) => x.id === decisionId);
    if (!d || d.status !== "pending") return;
    this.#emit({ kind: "decision.upsert", seq: 0, decision: { ...d, revision: d.revision + 1, status: "resolved", resolution: { by, at: this.#now(), verdict } } });
  }

  /** Publish a projection change (its `seq` is re-stamped by the host). */
  emit(delta: ProjectionDelta): void {
    this.#emit(delta);
  }

  // -- internals ------------------------------------------------------------

  #receipt(envelope: CommandEnvelope, status: "applied" | "accepted"): CommandReceipt {
    return { status, commandId: envelope.commandId, receiptId: this.#nextReceiptId(), at: this.#now() };
  }

  #nextReceiptId(): string {
    this.#receiptSeq += 1;
    return `rcpt-${String(this.#receiptSeq).padStart(4, "0")}`;
  }

  #reject(envelope: CommandEnvelope, reason: string): CommandReceipt {
    return { status: "rejected", commandId: envelope.commandId, receiptId: this.#nextReceiptId(), at: this.#now(), reason };
  }

  #execute(envelope: CommandEnvelope): CommandReceipt {
    this.executions.set(envelope.commandId, (this.executions.get(envelope.commandId) ?? 0) + 1);
    switch (envelope.kind) {
      case "decision.respond":
        return this.#decide(envelope, envelope.payload as CommandPayloads["decision.respond"]);
      case "orc.prompt": {
        const p = envelope.payload as CommandPayloads["orc.prompt"];
        const t = this.#state.threads.find((x) => x.id === p.threadId);
        if (!t) return this.#reject(envelope, `unknown orc thread ${p.threadId}`);
        if (p.mode === "steer" && t.activeTurnId === null) return this.#reject(envelope, "orc has no active turn to steer");
        this.#emit({
          kind: "thread.upsert",
          seq: 0,
          thread: { ...t, messages: [...t.messages, { id: `msg-${envelope.commandId}`, role: "user", text: p.text, at: this.#now(), commandId: envelope.commandId }] },
        });
        return this.#receipt(envelope, "applied");
      }
      case "orc.subthread.intervene": {
        const p = envelope.payload as CommandPayloads["orc.subthread.intervene"];
        const t = this.#state.threads.find((x) => x.id === p.threadId);
        const s = t?.subThreads.find((x) => x.id === p.subThreadId);
        if (!t || !s) return this.#reject(envelope, "unknown sub-thread");
        this.#emit({
          kind: "thread.upsert",
          seq: 0,
          thread: { ...t, subThreads: t.subThreads.map((x) => (x.id === s.id ? { ...x, status: "silent" as const, question: null } : x)) },
        });
        return this.#receipt(envelope, "applied");
      }
      case "policy.dial.set": {
        const { value } = envelope.payload as CommandPayloads["policy.dial.set"];
        if (!Number.isInteger(value) || value < AUTONOMY_DIAL.min || value > AUTONOMY_DIAL.max) {
          return this.#reject(envelope, `dial value ${value} is outside ${AUTONOMY_DIAL.min}–${AUTONOMY_DIAL.max}`);
        }
        this.#emit({ kind: "policy.changed", seq: 0, value });
        return this.#receipt(envelope, "applied");
      }
      case "workflow.stop": {
        const { workflowId } = envelope.payload as CommandPayloads["workflow.stop"];
        const w = this.#state.workflows.find((x) => x.id === workflowId);
        if (!w) return this.#reject(envelope, `unknown workflow ${workflowId}`);
        if (w.state === "done" || w.state === "error") return this.#reject(envelope, `workflow already ${w.state}`);
        this.#emit({ kind: "workflow.upsert", seq: 0, workflow: { ...w, state: "suspended", phase: "stopped from mobile", updatedAt: this.#now() } });
        return this.#receipt(envelope, "applied");
      }
      case "device.revoke": {
        const { deviceId } = envelope.payload as CommandPayloads["device.revoke"];
        const d = this.#state.devices.find((x) => x.id === deviceId);
        if (!d) return this.#reject(envelope, `unknown device ${deviceId}`);
        this.#emit({ kind: "device.upsert", seq: 0, device: { ...d, status: "revoked" } });
        return this.#receipt(envelope, "applied");
      }
      case "provider.instance.switch":
      case "sync.request":
        return this.#receipt(envelope, "applied");
      case "push.token.register":
        return this.#receipt(envelope, "accepted");
    }
  }

  #decide(envelope: CommandEnvelope, p: CommandPayloads["decision.respond"]): CommandReceipt {
    const d = this.#state.decisions.find((x) => x.id === p.decisionId);
    if (!d) return this.#reject(envelope, `unknown decision ${p.decisionId}`);
    if (d.status !== "pending" || (envelope.expectedRevision !== null && envelope.expectedRevision !== d.revision)) {
      const by = d.resolution?.by ?? "desktop";
      return {
        status: "conflict",
        commandId: envelope.commandId,
        receiptId: this.#nextReceiptId(),
        at: this.#now(),
        reason: d.status === "pending" ? `decision changed (revision ${envelope.expectedRevision} → ${d.revision})` : `already decided by ${by}`,
        resolvedBy: d.resolution ? { surface: d.resolution.by, at: d.resolution.at } : null,
      };
    }
    if (d.alwaysEscalate && !p.acknowledgedAlwaysEscalate) {
      return this.#reject(envelope, `${d.alwaysEscalate.actionClass} is an always-escalate action and needs explicit acknowledgement`);
    }
    if (p.response.action === "escalate") {
      return this.#receipt(envelope, "applied"); // snoozed; stays pending, audited daemon-side
    }
    const verdict = p.response.action === "vote" ? `vote:${p.response.optionId}` : p.response.action;
    this.#emit({ kind: "decision.upsert", seq: 0, decision: { ...d, revision: d.revision + 1, status: "resolved", resolution: { by: "mobile", at: this.#now(), verdict } } });
    return this.#receipt(envelope, "applied");
  }

  #emit(delta: ProjectionDelta): void {
    this.#seq += 1;
    const stamped = { ...delta, seq: this.#seq } as ProjectionDelta;
    this.#log.push(stamped);
    this.#state = applyToProjections(this.#state, stamped);
  }
}

function replace<T>(rows: readonly T[], row: T, idOf: (r: T) => string): T[] {
  const id = idOf(row);
  return rows.some((r) => idOf(r) === id) ? rows.map((r) => (idOf(r) === id ? row : r)) : [...rows, row];
}

function applyToProjections(s: Projections, d: ProjectionDelta): Projections {
  switch (d.kind) {
    case "decision.upsert":
      return { ...s, decisions: replace(s.decisions, d.decision, (x) => x.id) };
    case "thread.upsert":
      return { ...s, threads: replace(s.threads, d.thread, (x) => x.id) };
    case "workflow.upsert":
      return { ...s, workflows: replace(s.workflows, d.workflow, (x) => x.id) };
    case "diff.upsert":
      return { ...s, diffs: replace(s.diffs, d.diff, (x) => `${x.workflowId}/${x.turnId}`) };
    case "account.upsert":
      return { ...s, accounts: replace(s.accounts, d.account, (x) => x.id) };
    case "failover.upsert":
      return { ...s, failovers: replace(s.failovers, d.failover, (x) => x.id) };
    case "quota.recovered":
      return { ...s, accounts: s.accounts.map((a) => (a.id === d.providerInstanceId ? { ...a, recoveredAt: d.recoveredAt } : a)) };
    case "budget.set":
      return { ...s, budget: d.budget };
    case "device.upsert":
      return { ...s, devices: replace(s.devices, d.device, (x) => x.id) };
    case "policy.changed":
      return { ...s, autonomy: { ...s.autonomy, value: d.value } };
  }
}
