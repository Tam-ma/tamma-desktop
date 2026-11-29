import type { FrameType, RelayErrorCode, Role } from "@tamma/saqr-protocol/protocol";

/**
 * Counters-only structured logging. The field types are deliberately narrow:
 * numbers, booleans, and closed string unions (roles, frame types, error
 * codes). There is no field that can carry a free-form string, so frame
 * content, routing handles or ciphertext cannot be logged by construction
 * (and the log-scrub test plants canaries to prove it at runtime).
 */
export type RelayLogEvent =
  | "do.start"
  | "socket.accepted"
  | "socket.refused"
  | "socket.closed"
  | "socket.error"
  | "frame.forwarded"
  | "frame.held"
  | "frame.refused"
  | "frame.duplicate"
  | "hold.flushed"
  | "hold.expired"
  | "hold.delivered"
  | "wake.sent"
  | "wake.suppressed"
  | "wake.failed"
  | "allowlist.synced"
  | "device.revoked"
  | "pairing.opened"
  | "pairing.approved"
  | "sweep";

export interface RelayLogFields {
  readonly role?: Role;
  readonly frameType?: FrameType;
  readonly code?: RelayErrorCode;
  readonly bytes?: number;
  readonly count?: number;
  readonly depth?: number;
  readonly status?: number;
  readonly closeCode?: number;
  readonly holdable?: boolean;
}

export interface RelayLogger {
  log(event: RelayLogEvent, fields?: RelayLogFields): void;
}

export const consoleLogger: RelayLogger = {
  log(event, fields) {
    // opacity-allow(console): the single sink for counters-only, type-restricted log fields.
    console.log(JSON.stringify({ relay: event, ...fields }));
  },
};

export const silentLogger: RelayLogger = { log() {} };
