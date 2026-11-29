/**
 * The relay wire vocabulary, imported verbatim from `apps/relay` (D7-3) so the
 * phone and the relay can never drift: envelope layout, hold-state taxonomy,
 * TTLs, id patterns, error messages and the versioned privacy statement.
 */

export {
  COMMAND_ID_PATTERN,
  DEVICE_ID_PATTERN,
  HOLD_STATES,
  HOLD_TTL_MS,
  HOLDABLE_FRAME_TYPES,
  HOST_ID_PATTERN,
  MAX_FRAME_BYTES,
  PROTOCOL_VERSION,
  RELAY_ERROR_MESSAGES,
  WAKE_CODE_PATTERN,
  type FrameType,
  type HoldState,
  type HoldStateItem,
  type RelayControl,
  type RelayErrorCode,
} from "@tamma/relay/protocol";
export { decodeEnvelopeHeader, encodeEnvelope, type FrameHeader } from "@tamma/relay/envelope";
export { PRIVACY_STATEMENT, type PrivacyStatement } from "@tamma/relay/privacy";
export type { WakePayload } from "@tamma/relay/push";

import type { RelayControl } from "@tamma/relay/protocol";

/** The relay's per-frame hold receipt control message. */
export type HoldReceipt = Extract<RelayControl, { t: "hold.receipt" }>;
