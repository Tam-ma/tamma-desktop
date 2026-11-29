/**
 * The mobile command surface — an explicit allowlist (MOBILE-REMOTE §1: "an
 * explicit method and scope allowlist"). Anything not listed here cannot be
 * built, queued or sent from the phone. There is no PTY / terminal / shell
 * command by design: mobile talks to the resident `orc`.
 */

import type { HoldReceipt } from "../contracts/relay";
import type { SurfaceKind } from "../contracts/model";

export const COMMAND_KINDS = [
  "orc.prompt",
  "orc.subthread.intervene",
  "decision.respond",
  "policy.dial.set",
  "workflow.stop",
  "provider.instance.switch",
  "device.revoke",
  "push.token.register",
  "sync.request",
] as const;
export type CommandKind = (typeof COMMAND_KINDS)[number];

export interface CommandSpec {
  /** Relay frame type (routing metadata only). */
  readonly frameType: "command" | "prompt";
  /** May the relay hold it for an offline host (≤ 24 h)? */
  readonly holdable: boolean;
  /** May it wait in the phone's offline queue? Live-only commands refuse honestly instead. */
  readonly queueable: boolean;
  /** Queue supersede rule: a newer item for the same target replaces an unsent older one. */
  readonly supersede: "latest-wins" | "additive";
}

/**
 * Approval verdicts may queue on the phone (UX §5.2) but are never held at the
 * relay: they are re-validated live against the card's CAS revision. Policy,
 * stop, account-switch and revocation are live-only — the UI must report
 * "unreachable", never promise them (MOBILE-REMOTE §5).
 */
export const COMMAND_SPECS: Readonly<Record<CommandKind, CommandSpec>> = Object.freeze({
  "orc.prompt": { frameType: "prompt", holdable: true, queueable: true, supersede: "additive" },
  "orc.subthread.intervene": { frameType: "prompt", holdable: true, queueable: true, supersede: "latest-wins" },
  "decision.respond": { frameType: "command", holdable: false, queueable: true, supersede: "latest-wins" },
  "policy.dial.set": { frameType: "command", holdable: false, queueable: false, supersede: "latest-wins" },
  "workflow.stop": { frameType: "command", holdable: false, queueable: false, supersede: "latest-wins" },
  "provider.instance.switch": { frameType: "command", holdable: false, queueable: false, supersede: "latest-wins" },
  "device.revoke": { frameType: "command", holdable: false, queueable: false, supersede: "latest-wins" },
  "push.token.register": { frameType: "command", holdable: true, queueable: true, supersede: "latest-wins" },
  "sync.request": { frameType: "command", holdable: false, queueable: false, supersede: "latest-wins" },
});

export type DecisionResponse =
  | { readonly action: "approve" }
  | { readonly action: "reject"; readonly note: string | null }
  | { readonly action: "vote"; readonly optionId: string }
  | { readonly action: "escalate"; readonly until: number | null; readonly reason: string };

export interface CommandPayloads {
  "orc.prompt": {
    readonly threadId: string;
    readonly text: string;
    /** Queue after the active turn, or steer the active turn (desktop §8.3 semantics). */
    readonly mode: "queue" | "steer";
    readonly source: "keyboard" | "voice" | "share";
  };
  "orc.subthread.intervene": { readonly threadId: string; readonly subThreadId: string; readonly text: string };
  "decision.respond": {
    readonly decisionId: string;
    readonly response: DecisionResponse;
    /** Explicit human acknowledgement for Always-Escalate floor actions. */
    readonly acknowledgedAlwaysEscalate: boolean;
  };
  "policy.dial.set": { readonly value: number };
  "workflow.stop": { readonly workflowId: string };
  "provider.instance.switch": { readonly workflowId: string; readonly toAccountId: string };
  "device.revoke": { readonly deviceId: string };
  "push.token.register": { readonly platform: "apns" | "fcm"; readonly token: string };
  "sync.request": { readonly afterSeq: number | null; readonly storeId: string | null };
}

export interface CommandEnvelope<K extends CommandKind = CommandKind> {
  readonly v: 1;
  readonly commandId: string;
  readonly kind: K;
  readonly hostId: string;
  readonly deviceId: string;
  readonly issuedAt: number;
  /** CAS guard (decision revision, run generation, …) or `null`. */
  readonly expectedRevision: number | null;
  readonly surface: "mobile";
  readonly payload: CommandPayloads[K];
}

/** The daemon's verdict for a command id (idempotent: a replay returns the original). */
export type CommandReceipt =
  | { readonly status: "accepted"; readonly commandId: string; readonly receiptId: string; readonly at: number }
  | { readonly status: "applied"; readonly commandId: string; readonly receiptId: string; readonly at: number }
  | {
      readonly status: "conflict";
      readonly commandId: string;
      readonly receiptId: string;
      readonly at: number;
      /** The daemon's reason, rendered verbatim. */
      readonly reason: string;
      readonly resolvedBy: { readonly surface: SurfaceKind; readonly at: number } | null;
    }
  | {
      readonly status: "rejected";
      readonly commandId: string;
      readonly receiptId: string;
      readonly at: number;
      readonly reason: string;
    };

export type SendOutcome =
  | { readonly kind: "receipt"; readonly receipt: CommandReceipt }
  /** The relay stored the ciphertext for an offline host — proves storage only, not delivery. */
  | { readonly kind: "held"; readonly hold: HoldReceipt }
  /** No receipt: the command may or may not have arrived. Retrying the same id is safe. */
  | { readonly kind: "unreachable"; readonly reason: string };

export function isCommandKind(value: unknown): value is CommandKind {
  return typeof value === "string" && (COMMAND_KINDS as readonly string[]).includes(value);
}
