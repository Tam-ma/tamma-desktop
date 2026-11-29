/**
 * The one command wrapper every screen uses (D7-4 D3): builds UUIDv7-tagged,
 * CAS-guarded envelopes from the allowlist, sends them over the active
 * channel, and caches terminal receipts so a replay of the same `commandId`
 * returns the original verdict instead of executing twice.
 */

import { COMMAND_SPECS, isCommandKind, type CommandEnvelope, type CommandKind, type CommandPayloads, type CommandReceipt, type SendOutcome } from "./kinds";

export interface DeviceIdentity {
  readonly hostId: string;
  readonly deviceId: string;
}

/** Transport-agnostic: the sealed relay/direct channel in production, an in-process host in demo mode. */
export interface CommandChannel {
  send(envelope: CommandEnvelope): Promise<SendOutcome>;
}

export class CommandNotAllowedError extends Error {
  constructor(kind: string) {
    super(`command kind "${kind}" is not on the mobile allowlist`);
    this.name = "CommandNotAllowedError";
  }
}

export interface CommandClientDeps {
  readonly identity: DeviceIdentity;
  readonly channel: CommandChannel;
  readonly newId: () => string;
  readonly now: () => number;
}

export interface BuildOptions {
  readonly expectedRevision?: number | null;
  /** Reuse an id (queue replay); otherwise a fresh UUIDv7. */
  readonly commandId?: string;
}

export class CommandClient {
  readonly #deps: CommandClientDeps;
  readonly #receipts = new Map<string, CommandReceipt>();

  constructor(deps: CommandClientDeps) {
    this.#deps = deps;
  }

  build<K extends CommandKind>(kind: K, payload: CommandPayloads[K], options: BuildOptions = {}): CommandEnvelope<K> {
    if (!isCommandKind(kind)) throw new CommandNotAllowedError(String(kind));
    return Object.freeze({
      v: 1,
      commandId: options.commandId ?? this.#deps.newId(),
      kind,
      hostId: this.#deps.identity.hostId,
      deviceId: this.#deps.identity.deviceId,
      issuedAt: this.#deps.now(),
      expectedRevision: options.expectedRevision ?? null,
      surface: "mobile",
      payload,
    });
  }

  /** Send (or replay) an envelope. A cached terminal receipt short-circuits the wire. */
  async send(envelope: CommandEnvelope): Promise<SendOutcome> {
    if (!isCommandKind(envelope.kind)) throw new CommandNotAllowedError(String(envelope.kind));
    const cached = this.#receipts.get(envelope.commandId);
    if (cached) return { kind: "receipt", receipt: cached };
    let outcome: SendOutcome;
    try {
      outcome = await this.#deps.channel.send(envelope);
    } catch (error) {
      outcome = { kind: "unreachable", reason: error instanceof Error ? error.message : "transport error" };
    }
    if (outcome.kind === "receipt" && outcome.receipt.status !== "accepted") {
      this.#receipts.set(envelope.commandId, outcome.receipt);
    }
    return outcome;
  }

  /** Record a receipt that arrived out of band (sync, late response). */
  recordReceipt(receipt: CommandReceipt): void {
    if (receipt.status !== "accepted") this.#receipts.set(receipt.commandId, receipt);
  }

  receiptFor(commandId: string): CommandReceipt | undefined {
    return this.#receipts.get(commandId);
  }

  static specOf(kind: CommandKind) {
    return COMMAND_SPECS[kind];
  }
}
