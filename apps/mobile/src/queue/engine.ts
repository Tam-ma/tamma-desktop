/**
 * Offline Prompt Queue engine (D7-5 D3).
 *
 * - Durable: every mutation is persisted before it is observable.
 * - Idempotent: an item's `commandId` is fixed for life; every retry, replay
 *   after restart and route change re-sends the *same* id, so the daemon's
 *   `command_receipts` converge on one execution (at-most-once).
 * - Ordered: replay is oldest-first and serial; a transport failure stops the
 *   drain so later items never overtake earlier ones.
 * - Honest: the six-state taxonomy only, every failure carries the daemon's or
 *   relay's own reason, relay expiry renders `failed: expired — not delivered`.
 */

import { backoffDelay, DEFAULT_BACKOFF, type BackoffPolicy } from "../core/backoff";
import { HOLD_TTL_MS, RELAY_ERROR_MESSAGES, type HoldReceipt, type HoldState, type HoldStateItem } from "../contracts/relay";
import type { RouteKind } from "../contracts/model";
import { COMMAND_SPECS, type CommandKind, type CommandPayloads, type CommandReceipt, type SendOutcome } from "../commands/kinds";
import { canTransition, TERMINAL_QUEUE_STATES, type QueueFailure, type QueueState } from "@tamma/saqr-protocol/queue";
import type { DurableQueueStorage } from "./storage";

/** Kinds whose `COMMAND_SPECS[kind].queueable` is true (pinned by a test). */
export const QUEUEABLE_KINDS = ["orc.prompt", "orc.subthread.intervene", "decision.respond", "push.token.register"] as const satisfies readonly CommandKind[];
export type QueueableKind = (typeof QUEUEABLE_KINDS)[number];

export interface RelayHoldInfo {
  readonly state: HoldState;
  readonly expiresAt: number;
  readonly deliveryAttempts: number;
}

export interface QueueItem<K extends QueueableKind = QueueableKind> {
  readonly commandId: string;
  readonly kind: K;
  readonly payload: CommandPayloads[K];
  /** Supersede / inline-chip scope, e.g. `thread:t1`, `decision:d7`. */
  readonly targetKey: string;
  readonly expectedRevision: number | null;
  /** Replay order (a replacement inherits the order of what it replaced). */
  readonly order: number;
  readonly createdAt: number;
  readonly updatedAt: number;
  readonly state: QueueState;
  readonly attempts: number;
  readonly nextAttemptAt: number | null;
  readonly lastRoute: RouteKind | null;
  readonly receiptId: string | null;
  readonly failure: QueueFailure | null;
  readonly supersededBy: string | null;
  readonly relayHold: RelayHoldInfo | null;
  readonly history: readonly { readonly state: QueueState; readonly at: number }[];
}

export interface QueueSink {
  readonly route: () => RouteKind | null;
  send(item: QueueItem): Promise<SendOutcome>;
}

export class QueueStateError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "QueueStateError";
  }
}

export interface EnqueueInput<K extends QueueableKind> {
  readonly kind: K;
  readonly payload: CommandPayloads[K];
  readonly targetKey: string;
  readonly expectedRevision?: number | null;
}

export interface DrainSummary {
  readonly attempted: number;
  readonly delivered: number;
  readonly acked: number;
  readonly held: number;
  readonly failed: number;
  readonly stoppedOnUnreachable: boolean;
}

export interface QueueEngineDeps {
  readonly storage: DurableQueueStorage;
  readonly now: () => number;
  readonly newId: () => string;
  readonly random?: () => number;
  readonly backoff?: BackoffPolicy;
  /** Items never sent within this window fail as expired (matches the relay's 24 h hold TTL). */
  readonly localTtlMs?: number;
}

export const EXPIRED_NOT_DELIVERED = "expired — not delivered";

export class PromptQueueEngine {
  readonly #deps: QueueEngineDeps;
  #items: QueueItem[];
  #nextOrder: number;
  #draining: Promise<DrainSummary> | null = null;
  readonly #listeners = new Set<(items: readonly QueueItem[]) => void>();

  private constructor(deps: QueueEngineDeps, items: QueueItem[]) {
    this.#deps = deps;
    this.#items = items;
    this.#nextOrder = items.reduce((max, item) => Math.max(max, item.order + 1), 0);
  }

  /**
   * Open from durable storage. An item found mid-`sending` means the process
   * died before a verdict: it returns to `queued-local` (same id — safe), unless
   * the relay is holding it, which is reconciled through hold states instead.
   */
  static async open(deps: QueueEngineDeps): Promise<PromptQueueEngine> {
    const loaded = await deps.storage.load();
    const now = deps.now();
    let recovered = false;
    const items = loaded.map((item) => {
      if (item.state === "sending" && item.relayHold?.state !== "held") {
        recovered = true;
        return { ...item, state: "queued-local" as const, updatedAt: now, history: [...item.history, { state: "queued-local" as const, at: now }] };
      }
      return item;
    });
    const engine = new PromptQueueEngine(deps, items);
    if (recovered) await deps.storage.save(engine.#items);
    return engine;
  }

  list(): readonly QueueItem[] {
    return [...this.#items].sort((a, b) => a.order - b.order || a.createdAt - b.createdAt);
  }

  get(commandId: string): QueueItem | undefined {
    return this.#items.find((item) => item.commandId === commandId);
  }

  /** Items still owed a verdict (badge / "N queued" chip). */
  pending(targetKey?: string): readonly QueueItem[] {
    return this.list().filter(
      (item) => !TERMINAL_QUEUE_STATES.has(item.state) && (targetKey === undefined || item.targetKey === targetKey),
    );
  }

  subscribe(listener: (items: readonly QueueItem[]) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  async enqueue<K extends QueueableKind>(input: EnqueueInput<K>): Promise<QueueItem<K>> {
    const spec = COMMAND_SPECS[input.kind];
    if (!spec.queueable) throw new QueueStateError(`${input.kind} needs a live connection and cannot be queued`);
    const now = this.#deps.now();
    const item: QueueItem<K> = {
      commandId: this.#deps.newId(),
      kind: input.kind,
      payload: input.payload,
      targetKey: input.targetKey,
      expectedRevision: input.expectedRevision ?? null,
      order: this.#nextOrder++,
      createdAt: now,
      updatedAt: now,
      state: "queued-local",
      attempts: 0,
      nextAttemptAt: null,
      lastRoute: null,
      receiptId: null,
      failure: null,
      supersededBy: null,
      relayHold: null,
      history: [{ state: "queued-local", at: now }],
    };
    if (spec.supersede === "latest-wins") {
      // Superseded detection: an unsent older item for the same target is replaced.
      for (const old of this.#items) {
        if (old.targetKey === item.targetKey && old.kind === item.kind && this.#isEditable(old)) {
          this.#replaceItem(old.commandId, this.#transition(old, "superseded", { supersededBy: item.commandId }));
        }
      }
    }
    this.#items.push(item as QueueItem);
    await this.#commit();
    return item;
  }

  /**
   * Edit in place. Only while the item has never left the phone — once a send
   * was attempted it may already be on the workstation, so the old payload is
   * kept (honest) and the edit is refused.
   */
  async edit<K extends QueueableKind>(commandId: string, payload: CommandPayloads[K]): Promise<QueueItem> {
    const item = this.#require(commandId);
    if (!this.#isEditable(item)) throw new QueueStateError(this.notEditableReason(item) ?? "not editable");
    const next = { ...item, payload, updatedAt: this.#deps.now() } as QueueItem;
    this.#replaceItem(commandId, next);
    await this.#commit();
    return next;
  }

  /** Replace with a new item (new command id) that keeps the old one's queue position. */
  async replace<K extends QueueableKind>(commandId: string, payload: CommandPayloads[K]): Promise<QueueItem> {
    const old = this.#require(commandId);
    if (!this.#isEditable(old)) throw new QueueStateError(this.notEditableReason(old) ?? "not replaceable");
    const now = this.#deps.now();
    const fresh: QueueItem = {
      ...old,
      commandId: this.#deps.newId(),
      payload,
      createdAt: now,
      updatedAt: now,
      history: [{ state: "queued-local", at: now }],
    } as QueueItem;
    this.#replaceItem(commandId, this.#transition(old, "superseded", { supersededBy: fresh.commandId }));
    this.#items.push(fresh);
    await this.#commit();
    return fresh;
  }

  /** Local-only deletion (no daemon involvement). Refused only while a send is in flight. */
  async remove(commandId: string): Promise<void> {
    const item = this.#require(commandId);
    if (item.state === "sending" && item.relayHold === null) {
      throw new QueueStateError("in flight — wait for the receipt before deleting");
    }
    this.#items = this.#items.filter((i) => i.commandId !== commandId);
    await this.#commit();
  }

  /** Explicit user retry of a retryable failure. Same command id: the daemon dedupes. */
  async retry(commandId: string): Promise<QueueItem> {
    const item = this.#require(commandId);
    if (item.state !== "failed" || !item.failure?.retryable) {
      throw new QueueStateError("only retryable failures can be retried");
    }
    const now = this.#deps.now();
    const next = this.#transition(item, "queued-local", { failure: null, nextAttemptAt: null, relayHold: null, createdAt: now });
    this.#replaceItem(commandId, next);
    await this.#commit();
    return next;
  }

  notEditableReason(item: QueueItem): string | null {
    if (item.state !== "queued-local") return `already ${item.state}`;
    if (item.attempts > 0) return "a send was attempted — it may already be on the workstation";
    return null;
  }

  /** Replay oldest-first, at-most-once per verdict. Single-flight. */
  drain(sink: QueueSink): Promise<DrainSummary> {
    if (this.#draining) return this.#draining;
    const run = this.#drain(sink).finally(() => {
      this.#draining = null;
    });
    this.#draining = run;
    return run;
  }

  /** A late daemon receipt (sync, delayed response) for a known command. */
  async applyReceipt(receipt: CommandReceipt): Promise<void> {
    const item = this.get(receipt.commandId);
    if (!item) return;
    const next = this.#fromReceipt(item, receipt);
    if (next === item) return;
    this.#replaceItem(item.commandId, next);
    await this.#commit();
  }

  /** Fold the relay's per-frame hold receipt into the item (D7-3 → J-10 taxonomy). */
  async applyHoldReceipt(receipt: HoldReceipt): Promise<void> {
    await this.applyHoldStates([
      {
        dedupeKey: receipt.dedupeKey,
        commandId: receipt.commandId,
        frameType: "prompt",
        state: receipt.state,
        arrivedAt: receipt.arrivedAt,
        expiresAt: receipt.expiresAt,
        deliveredAt: receipt.deliveredAt,
        expiredAt: receipt.expiredAt,
        reason: receipt.reason,
        deliveryAttempts: receipt.deliveryAttempts,
      },
    ]);
  }

  /** Reconcile a `hold.states` page from the relay. */
  async applyHoldStates(items: readonly HoldStateItem[]): Promise<void> {
    let changed = false;
    for (const hold of items) {
      const id = hold.commandId ?? hold.dedupeKey;
      const item = this.get(id);
      if (!item || TERMINAL_QUEUE_STATES.has(item.state)) continue;
      const next = this.#fromHold(item, hold);
      if (next !== item) {
        this.#replaceItem(item.commandId, next);
        changed = true;
      }
    }
    if (changed) await this.#commit();
  }

  async #drain(sink: QueueSink): Promise<DrainSummary> {
    const summary = { attempted: 0, delivered: 0, acked: 0, held: 0, failed: 0, stoppedOnUnreachable: false };
    for (const candidate of this.list()) {
      const item = this.get(candidate.commandId);
      if (!item || item.state !== "queued-local") continue;
      const now = this.#deps.now();
      if (item.nextAttemptAt !== null && item.nextAttemptAt > now) {
        summary.stoppedOnUnreachable = true; // preserve order: do not overtake a backing-off item
        break;
      }
      const ttl = this.#deps.localTtlMs ?? HOLD_TTL_MS;
      if (now - item.createdAt >= ttl) {
        this.#replaceItem(item.commandId, this.#fail(item, { code: "expired-not-delivered", reason: EXPIRED_NOT_DELIVERED, retryable: true, conflict: null }));
        summary.failed += 1;
        await this.#commit();
        continue;
      }
      const route = sink.route();
      if (route === null) {
        summary.stoppedOnUnreachable = true;
        break;
      }
      const sending = this.#transition(item, "sending", { attempts: item.attempts + 1, lastRoute: route, nextAttemptAt: null });
      this.#replaceItem(item.commandId, sending);
      await this.#commit();
      summary.attempted += 1;

      let outcome: SendOutcome;
      try {
        outcome = await sink.send(sending);
      } catch (error) {
        outcome = { kind: "unreachable", reason: error instanceof Error ? error.message : "transport error" };
      }
      const current = this.get(item.commandId);
      if (!current) continue; // deleted meanwhile (only possible via hold path)

      if (outcome.kind === "unreachable") {
        const delay = backoffDelay(current.attempts, this.#deps.backoff ?? DEFAULT_BACKOFF, this.#deps.random ?? Math.random);
        this.#replaceItem(current.commandId, this.#transition(current, "queued-local", { nextAttemptAt: this.#deps.now() + delay }));
        await this.#commit();
        summary.stoppedOnUnreachable = true;
        break;
      }
      if (outcome.kind === "held") {
        await this.applyHoldReceipt(outcome.hold);
        summary.held += 1;
        continue;
      }
      const next = this.#fromReceipt(current, outcome.receipt);
      this.#replaceItem(current.commandId, next);
      await this.#commit();
      if (next.state === "delivered") summary.delivered += 1;
      else if (next.state === "acked") summary.acked += 1;
      else if (next.state === "failed") summary.failed += 1;
    }
    return summary;
  }

  #fromReceipt(item: QueueItem, receipt: CommandReceipt): QueueItem {
    switch (receipt.status) {
      case "accepted":
        return canTransition(item.state, "delivered") ? this.#transition(item, "delivered", { receiptId: receipt.receiptId, relayHold: null }) : item;
      case "applied":
        return canTransition(item.state, "acked") ? this.#transition(item, "acked", { receiptId: receipt.receiptId, relayHold: null }) : item;
      case "conflict":
        return canTransition(item.state, "failed")
          ? this.#fail(item, {
              code: "conflict",
              reason: receipt.reason,
              retryable: false,
              conflict: receipt.resolvedBy ? { by: receipt.resolvedBy.surface, at: receipt.resolvedBy.at } : null,
            }, receipt.receiptId)
          : item;
      case "rejected":
        return canTransition(item.state, "failed")
          ? this.#fail(item, { code: "rejected", reason: receipt.reason, retryable: false, conflict: null }, receipt.receiptId)
          : item;
    }
  }

  #fromHold(item: QueueItem, hold: HoldStateItem): QueueItem {
    const info: RelayHoldInfo = { state: hold.state, expiresAt: hold.expiresAt, deliveryAttempts: hold.deliveryAttempts };
    switch (hold.state) {
      case "held":
        if (item.state === "queued-local" || item.state === "sending") {
          return { ...item, state: "sending", relayHold: info, updatedAt: this.#deps.now(), history: item.state === "sending" ? item.history : [...item.history, { state: "sending", at: this.#deps.now() }] };
        }
        return item;
      case "delivered":
        return item.state === "sending" ? this.#transition(item, "delivered", { relayHold: info }) : item;
      case "expired":
        if (!canTransition(item.state, "failed")) return item;
        // Sent but never acknowledged by the host: it may have executed — say so.
        return hold.deliveryAttempts > 0
          ? this.#fail({ ...item, relayHold: info }, { code: "delivery-unconfirmed", reason: RELAY_ERROR_MESSAGES.DELIVERY_UNCONFIRMED, retryable: true, conflict: null })
          : this.#fail({ ...item, relayHold: info }, { code: "expired-not-delivered", reason: EXPIRED_NOT_DELIVERED, retryable: true, conflict: null });
      case "refused":
        if (!canTransition(item.state, "failed")) return item;
        return this.#fail({ ...item, relayHold: info }, {
          code: "refused",
          reason: hold.reason ? RELAY_ERROR_MESSAGES[hold.reason] : "The relay refused this frame.",
          retryable: hold.reason === "QUEUE_FULL" || hold.reason === "RATE_LIMITED",
          conflict: null,
        });
    }
  }

  #fail(item: QueueItem, failure: QueueFailure, receiptId: string | null = item.receiptId): QueueItem {
    return this.#transition(item, "failed", { failure, receiptId });
  }

  #transition(item: QueueItem, to: QueueState, patch: Partial<QueueItem> = {}): QueueItem {
    if (!canTransition(item.state, to)) throw new QueueStateError(`illegal transition ${item.state} → ${to}`);
    const at = this.#deps.now();
    return { ...item, ...patch, state: to, updatedAt: at, history: [...item.history, { state: to, at }] } as QueueItem;
  }

  #isEditable(item: QueueItem): boolean {
    return this.notEditableReason(item) === null;
  }

  #require(commandId: string): QueueItem {
    const item = this.get(commandId);
    if (!item) throw new QueueStateError(`unknown queue item ${commandId}`);
    return item;
  }

  #replaceItem(commandId: string, next: QueueItem): void {
    this.#items = this.#items.map((item) => (item.commandId === commandId ? next : item));
  }

  async #commit(): Promise<void> {
    await this.#deps.storage.save(this.#items);
    const snapshot = this.list();
    for (const listener of [...this.#listeners]) listener(snapshot);
  }
}
