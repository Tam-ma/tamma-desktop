/**
 * The relay wire vocabulary, imported verbatim from `@tamma/saqr-protocol` so the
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
} from "@tamma/saqr-protocol/protocol";
export { decodeEnvelopeHeader, encodeEnvelope, type FrameHeader } from "@tamma/saqr-protocol/envelope";
export { PRIVACY_STATEMENT, type PrivacyStatement } from "@tamma/saqr-protocol/privacy";
export type { WakePayload } from "@tamma/saqr-protocol/push";

import type { RelayControl } from "@tamma/saqr-protocol/protocol";

/** The relay's per-frame hold receipt control message. */
export type HoldReceipt = Extract<RelayControl, { t: "hold.receipt" }>;
