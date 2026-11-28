/**
 * Relay wire protocol v1 — constants, routing types, typed errors and the
 * control-message vocabulary (Story D7-3).
 *
 * Two kinds of WebSocket message exist and they never mix:
 *
 * - **Binary** messages are opaque E2EE frames (see `envelope.ts`): a small
 *   routing header the relay reads, followed by ciphertext the relay never
 *   reads. The relay forwards or holds the *original bytes* unchanged.
 * - **Text** messages are control JSON (acks, hold-state queries, allowlist
 *   mirror updates, receipts, typed errors). Control messages never carry
 *   ciphertext or application content — only routing handles, counts,
 *   timestamps and state names.
 */

export const PROTOCOL_VERSION = 1 as const;

const KiB = 1024;
const MiB = 1024 * KiB;
const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** Outer frame cap, inclusive of envelope overhead (MOBILE-REMOTE §5). */
export const MAX_FRAME_BYTES = 1 * MiB;
/** Cap on the routing header inside an envelope. */
export const MAX_HEADER_BYTES = 2 * KiB;
/**
 * Cap on a text control message. Sized so a full ack batch (maxAcksPerMessage
 * entries with maximum-length routing handles, ~290 B each) always fits.
 */
export const MAX_CONTROL_BYTES = 64 * KiB;
/** Maximum time a holdable frame waits for its host. */
export const HOLD_TTL_MS = 1 * DAY;

/** A token bucket: sustained `ratePerSec` refill with `burst` capacity. */
export interface BucketSpec {
  readonly ratePerSec: number;
  readonly burst: number;
}

export interface RelayLimits {
  readonly maxHeldFramesPerHost: number;
  readonly maxHeldFramesPerDevice: number;
  readonly maxHeldBytesPerHost: number;
  readonly maxHeldBytesPerDevice: number;
  /** Cap on non-held bookkeeping rows (delivered/expired/refused tombstones). */
  readonly maxTombstonesPerHost: number;
  /** Per-device tombstone cap, enforced first so one device cannot evict another's receipts. */
  readonly maxTombstonesPerDevice: number;
  readonly maxDeviceSockets: number;
  readonly maxSocketsPerDevice: number;
  readonly maxAllowlistDevices: number;
  readonly maxRevokedDevices: number;
  readonly maxOpenPairingIntents: number;
  readonly maxPairingAttemptsPerIntent: number;
  readonly maxPairingIntentTtlMs: number;
  readonly holdQueryPageSize: number;
  readonly maxAcksPerMessage: number;
  /** DPoP proofs older than this are refused; `jti`s are remembered this long. */
  readonly dpopMaxAgeMs: number;
  readonly dpopMaxFutureSkewMs: number;
  readonly maxJtiEntries: number;
  readonly wakeCooldownMs: number;
  /** Delivered tombstones stay this long so late retries still dedupe. */
  readonly deliveredRetentionMs: number;
  /** Expiry/refusal receipts stay this long after the phone acks them. */
  readonly receiptRetentionAfterAckMs: number;
  /** Hard bound for receipts nobody ever acks. */
  readonly receiptHardRetentionMs: number;
  readonly rate: {
    readonly deviceFrames: BucketSpec;
    readonly deviceBytes: BucketSpec;
    readonly deviceHoldable: BucketSpec;
    readonly hostFrames: BucketSpec;
    readonly hostBytes: BucketSpec;
    readonly pairingFrames: BucketSpec;
    /** Device (re)connect attempts: buckets survive reconnects, so churn cannot reset budgets. */
    readonly deviceConnects: BucketSpec;
  };
}

export const DEFAULT_LIMITS: RelayLimits = Object.freeze({
  maxHeldFramesPerHost: 1000,
  maxHeldFramesPerDevice: 500,
  maxHeldBytesPerHost: 64 * MiB,
  maxHeldBytesPerDevice: 32 * MiB,
  maxTombstonesPerHost: 5000,
  maxTombstonesPerDevice: 500,
  maxDeviceSockets: 16,
  maxSocketsPerDevice: 4,
  maxAllowlistDevices: 64,
  maxRevokedDevices: 256,
  maxOpenPairingIntents: 4,
  maxPairingAttemptsPerIntent: 5,
  maxPairingIntentTtlMs: 5 * MINUTE,
  holdQueryPageSize: 50,
  maxAcksPerMessage: 200,
  dpopMaxAgeMs: 5 * MINUTE,
  dpopMaxFutureSkewMs: 1 * MINUTE,
  maxJtiEntries: 4096,
  wakeCooldownMs: 1 * MINUTE,
  deliveredRetentionMs: HOLD_TTL_MS,
  receiptRetentionAfterAckMs: 1 * DAY,
  receiptHardRetentionMs: 7 * DAY,
  rate: Object.freeze({
    deviceFrames: Object.freeze({ ratePerSec: 50, burst: 100 }),
    deviceBytes: Object.freeze({ ratePerSec: 4 * MiB, burst: 8 * MiB }),
    deviceHoldable: Object.freeze({ ratePerSec: 2, burst: 30 }),
    hostFrames: Object.freeze({ ratePerSec: 200, burst: 400 }),
    hostBytes: Object.freeze({ ratePerSec: 16 * MiB, burst: 32 * MiB }),
    pairingFrames: Object.freeze({ ratePerSec: 5, burst: 20 }),
    deviceConnects: Object.freeze({ ratePerSec: 0.2, burst: 10 }),
  }),
});

// ---------------------------------------------------------------------------
// Routing metadata
// ---------------------------------------------------------------------------

export const FRAME_TYPES = [
  "command",
  "prompt",
  "webhook",
  "response",
  "event",
  "stream",
  "pairing",
] as const;
export type FrameType = (typeof FRAME_TYPES)[number];

/** Only these may be held for an offline host (never streams — D2). */
export const HOLDABLE_FRAME_TYPES: readonly FrameType[] = ["command", "prompt", "webhook"];

export const ROLES = ["host", "device", "pairing"] as const;
export type Role = (typeof ROLES)[number];

/** Opaque routing handles: base64url-ish, bounded. */
export const HOST_ID_PATTERN = /^[A-Za-z0-9_-]{16,128}$/;
export const DEVICE_ID_PATTERN = /^[A-Za-z0-9_-]{8,128}$/;
export const PAIRING_HANDLE_PATTERN = /^[A-Za-z0-9_-]{16,128}$/;
export const COMMAND_ID_PATTERN = /^[A-Za-z0-9_-]{8,64}$/;
export const DEDUPE_KEY_PATTERN = /^[A-Za-z0-9_.:-]{8,128}$/;
export const WAKE_CODE_PATTERN = /^[A-Za-z0-9_-]{8,64}$/;
export const ENDPOINT_REF_PATTERN = /^[A-Za-z0-9_.:-]{1,256}$/;
export const JKT_PATTERN = /^[A-Za-z0-9_-]{43}$/;

// ---------------------------------------------------------------------------
// Hold states (the J-10 honest taxonomy, relay half)
// ---------------------------------------------------------------------------

export const HOLD_STATES = ["held", "delivered", "expired", "refused"] as const;
export type HoldState = (typeof HOLD_STATES)[number];

export interface HoldStateItem {
  readonly dedupeKey: string;
  readonly commandId: string | null;
  readonly frameType: FrameType;
  readonly state: HoldState;
  readonly arrivedAt: number;
  readonly expiresAt: number;
  readonly deliveredAt: number | null;
  readonly expiredAt: number | null;
  readonly reason: RelayErrorCode | null;
  /**
   * How many times the relay sent this frame to the host. `> 0` on an
   * `expired`/`refused` row means the host may have received (and executed)
   * it without acknowledging — reported as `DELIVERY_UNCONFIRMED`, never as a
   * plain "not delivered".
   */
  readonly deliveryAttempts: number;
}

export interface ExpiredAuditItem {
  readonly deviceId: string;
  readonly dedupeKey: string;
  readonly commandId: string | null;
  readonly frameType: FrameType;
  readonly arrivedAt: number;
  readonly expiredAt: number;
}

// ---------------------------------------------------------------------------
// Typed errors
// ---------------------------------------------------------------------------

export const RELAY_ERROR_CODES = [
  "BAD_REQUEST",
  "NOT_FOUND",
  "METHOD_NOT_ALLOWED",
  "UPGRADE_REQUIRED",
  "UNAUTHENTICATED",
  "DPOP_INVALID",
  "DPOP_REPLAYED",
  "HOST_KEY_MISMATCH",
  "HOST_MISMATCH",
  "DEVICE_UNKNOWN",
  "HOST_REVOKED",
  "ALLOWLIST_STALE",
  "PAIRING_UNAVAILABLE",
  "CONNECTION_LIMIT",
  "FRAME_TOO_LARGE",
  "CONTROL_TOO_LARGE",
  "MALFORMED_FRAME",
  "MALFORMED_CONTROL",
  "UNKNOWN_CONTROL",
  "ROUTING_MISMATCH",
  "FRAME_TYPE_NOT_ALLOWED",
  "NOT_HOLDABLE",
  "RATE_LIMITED",
  "QUEUE_FULL",
  "HOST_OFFLINE",
  "DEVICE_OFFLINE",
  "DELIVERY_UNCONFIRMED",
  "INTERNAL",
] as const;
export type RelayErrorCode = (typeof RELAY_ERROR_CODES)[number];

/**
 * Static, content-free messages. Error replies are built only from this table
 * plus routing handles — never from frame bytes — so an error path cannot
 * echo ciphertext or anything derived from it.
 */
export const RELAY_ERROR_MESSAGES: Readonly<Record<RelayErrorCode, string>> = Object.freeze({
  BAD_REQUEST: "Request is missing or has invalid routing parameters.",
  NOT_FOUND: "No such relay route.",
  METHOD_NOT_ALLOWED: "Method not allowed on this route.",
  UPGRADE_REQUIRED: "This route requires a WebSocket upgrade.",
  UNAUTHENTICATED: "A DPoP proof is required.",
  DPOP_INVALID: "The DPoP proof is invalid, stale or not bound to this request.",
  DPOP_REPLAYED: "The DPoP proof was already used.",
  HOST_KEY_MISMATCH: "The host key does not match this host id.",
  HOST_MISMATCH: "This relay mailbox belongs to a different host.",
  DEVICE_UNKNOWN: "The device is not in the host's approved registry.",
  HOST_REVOKED: "The host revoked this device.",
  ALLOWLIST_STALE: "The device registry mirror is stale; waiting for the host to re-confirm.",
  PAIRING_UNAVAILABLE: "No open pairing intent matches, or it expired or was used.",
  CONNECTION_LIMIT: "Too many connections for this host or device.",
  FRAME_TOO_LARGE: "Frame exceeds the 1 MiB relay limit.",
  CONTROL_TOO_LARGE: "Control message exceeds the size limit.",
  MALFORMED_FRAME: "Frame envelope or routing header is malformed.",
  MALFORMED_CONTROL: "Control message is malformed.",
  UNKNOWN_CONTROL: "Unknown control message for this role.",
  ROUTING_MISMATCH: "Frame routing does not match the authenticated connection.",
  FRAME_TYPE_NOT_ALLOWED: "This frame type is not allowed for this role.",
  NOT_HOLDABLE: "This frame cannot be held by the relay.",
  RATE_LIMITED: "Rate limit exceeded; retry later.",
  QUEUE_FULL: "The relay holding queue is full; the frame was not held.",
  HOST_OFFLINE: "The host is offline and this frame is not holdable.",
  DEVICE_OFFLINE: "The target device is not connected.",
  DELIVERY_UNCONFIRMED:
    "The relay sent this frame to the host but the host never acknowledged it; check the host before retrying.",
  INTERNAL: "Internal relay error.",
});

export const RELAY_ERROR_HTTP_STATUS: Readonly<Partial<Record<RelayErrorCode, number>>> =
  Object.freeze({
    BAD_REQUEST: 400,
    NOT_FOUND: 404,
    METHOD_NOT_ALLOWED: 405,
    UPGRADE_REQUIRED: 426,
    UNAUTHENTICATED: 401,
    DPOP_INVALID: 401,
    DPOP_REPLAYED: 401,
    HOST_KEY_MISMATCH: 403,
    HOST_MISMATCH: 409,
    DEVICE_UNKNOWN: 403,
    HOST_REVOKED: 403,
    ALLOWLIST_STALE: 503,
    PAIRING_UNAVAILABLE: 403,
    CONNECTION_LIMIT: 429,
    RATE_LIMITED: 429,
    HOST_OFFLINE: 503,
    INTERNAL: 500,
  });

export interface RelayErrorBody {
  readonly error: { readonly code: RelayErrorCode; readonly message: string };
}

/** Routing reference echoed on frame-level errors and receipts (no content). */
export interface FrameRef {
  readonly frameType?: FrameType;
  readonly commandId?: string;
  readonly dedupeKey?: string;
  readonly deviceId?: string;
}

// ---------------------------------------------------------------------------
// WebSocket close codes
// ---------------------------------------------------------------------------

export const CLOSE_CODES = Object.freeze({
  NORMAL: 1000,
  INTERNAL: 1011,
  SUPERSEDED: 4001,
  REVOKED: 4003,
  PAIRING_CLOSED: 4004,
  ALLOWLIST_STALE: 4008,
});

// ---------------------------------------------------------------------------
// Control messages
// ---------------------------------------------------------------------------

/** Host → relay. */
export type HostControl =
  /** Sent once per session after `hello`: the relay then sends the expired audit and flushes held frames. */
  | { readonly t: "hold.sync" }
  | { readonly t: "ack"; readonly acks: readonly { deviceId: string; dedupeKey: string }[] }
  | {
      readonly t: "allowlist.sync";
      readonly generation: number;
      readonly devices: readonly { deviceId: string; jkt: string }[];
    }
  | { readonly t: "allowlist.revoke"; readonly deviceId: string }
  | { readonly t: "pairing.open"; readonly pairingHandle: string; readonly ttlMs: number }
  | {
      readonly t: "pairing.approve";
      readonly pairingHandle: string;
      readonly deviceId: string;
      readonly jkt: string;
    }
  | { readonly t: "pairing.close"; readonly pairingHandle: string }
  | { readonly t: "wake.register"; readonly endpointRef: string; readonly wakeCode: string }
  | { readonly t: "wake.clear" }
  | { readonly t: "diag.query" };

/** Device → relay. */
export type DeviceControl =
  | {
      readonly t: "hold.query";
      readonly dedupeKeys?: readonly string[];
      readonly cursor?: number;
      readonly limit?: number;
    }
  | { readonly t: "receipt.ack"; readonly dedupeKeys: readonly string[] };

/** Relay → any socket. */
export type RelayControl =
  | {
      readonly t: "hello";
      readonly v: typeof PROTOCOL_VERSION;
      readonly role: Role;
      readonly hostOnline: boolean;
      readonly generation?: number;
    }
  | {
      readonly t: "error";
      readonly code: RelayErrorCode;
      readonly message: string;
      readonly ref?: FrameRef;
      readonly retryAfterMs?: number;
    }
  | {
      readonly t: "hold.receipt";
      readonly dedupeKey: string;
      readonly commandId: string | null;
      readonly state: HoldState;
      readonly duplicate: boolean;
      readonly forwarded: boolean;
      readonly arrivedAt: number;
      readonly expiresAt: number;
      readonly deliveredAt: number | null;
      readonly expiredAt: number | null;
      readonly reason: RelayErrorCode | null;
      readonly deliveryAttempts: number;
    }
  | {
      readonly t: "hold.states";
      readonly items: readonly HoldStateItem[];
      readonly unknown: readonly string[];
      readonly nextCursor: number | null;
    }
  | { readonly t: "hold.flush"; readonly count: number; readonly oldestArrivedAt: number | null }
  | { readonly t: "hold.expired"; readonly items: readonly ExpiredAuditItem[] }
  | { readonly t: "ack.result"; readonly delivered: number; readonly unknown: number }
  | { readonly t: "allowlist.ok"; readonly generation: number; readonly devices: number; readonly revoked: number }
  | { readonly t: "pairing.ok"; readonly pairingHandle: string; readonly state: "open" | "approved" | "closed" }
  | { readonly t: "pairing.approved"; readonly deviceId: string }
  | { readonly t: "wake.ok"; readonly registered: boolean }
  | { readonly t: "receipt.ok"; readonly acked: number }
  | {
      readonly t: "diag";
      readonly counters: Readonly<Record<string, number>>;
      readonly gauges: Readonly<Record<string, number>>;
    };

/** Text sent by clients that the runtime answers without waking the DO. */
export const AUTO_RESPONSE = Object.freeze({ request: "ping", response: "pong" });
