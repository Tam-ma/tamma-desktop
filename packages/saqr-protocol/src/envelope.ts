/**
 * Opaque frame envelope v1.
 *
 * ```
 * offset  size  field
 * 0       2     magic "TR" (0x54 0x52)
 * 2       1     envelope version (1)
 * 3       2     header length N (u16, big-endian, 1..MAX_HEADER_BYTES)
 * 5       N     routing header (UTF-8 JSON, routing metadata only)
 * 5+N     ...   ciphertext (opaque to the relay)
 * ```
 *
 * This is the only module that reads frame bytes, and it reads only the
 * routing-header region `[0, 5+N)`. The relay never slices, decodes, hashes or
 * logs the ciphertext region — it forwards or holds the original frame buffer
 * unchanged, so the host/phone receive byte-identical frames. (Enforced by the
 * opacity gate: `scripts/opacity-gate.ts`.)
 */

import {
  COMMAND_ID_PATTERN,
  DEDUPE_KEY_PATTERN,
  DEVICE_ID_PATTERN,
  FRAME_TYPES,
  HOLDABLE_FRAME_TYPES,
  HOST_ID_PATTERN,
  MAX_FRAME_BYTES,
  MAX_HEADER_BYTES,
  PROTOCOL_VERSION,
  type FrameType,
} from "./protocol.js";

export const ENVELOPE_MAGIC_0 = 0x54; // "T"
export const ENVELOPE_MAGIC_1 = 0x52; // "R"
export const ENVELOPE_PREFIX_BYTES = 5;

export interface FrameHeader {
  readonly v: typeof PROTOCOL_VERSION;
  readonly hostId: string;
  /** Sender device (device→host) or target device (host→device). */
  readonly deviceId: string;
  readonly frameType: FrameType;
  readonly holdable: boolean;
  readonly commandId?: string;
  readonly dedupeKey?: string;
}

const HEADER_KEYS = new Set(["v", "hostId", "deviceId", "frameType", "holdable", "commandId", "dedupeKey"]);

export type HeaderResult =
  | { readonly ok: true; readonly header: FrameHeader }
  | { readonly ok: false; readonly code: "MALFORMED_FRAME" | "NOT_HOLDABLE" | "FRAME_TOO_LARGE" };

/** The dedupe key for a holdable frame: explicit `dedupeKey`, else `commandId`. */
export function dedupeKeyOf(header: FrameHeader): string | null {
  return header.dedupeKey ?? header.commandId ?? null;
}

/**
 * Canonical routing-header bytes: keys in the fixed order `v`, `hostId`,
 * `deviceId`, `frameType`, `holdable`, `commandId`, `dedupeKey` — identical to
 * the Rust `tamma_saqr::envelope::FrameHeader` serialization, so both languages
 * frame (and bind as sealed AAD) the same bytes.
 */
export function encodeHeader(header: FrameHeader): Uint8Array {
  const canonical = {
    v: header.v,
    hostId: header.hostId,
    deviceId: header.deviceId,
    frameType: header.frameType,
    holdable: header.holdable,
    ...(header.commandId !== undefined ? { commandId: header.commandId } : {}),
    ...(header.dedupeKey !== undefined ? { dedupeKey: header.dedupeKey } : {}),
  };
  return new TextEncoder().encode(JSON.stringify(canonical));
}

/**
 * Client/test-side helper: wrap already-encrypted bytes in an envelope.
 * The relay itself never calls this (it never constructs frames).
 */
export function encodeEnvelope(header: FrameHeader, ciphertext: Uint8Array): Uint8Array {
  const headerBytes = encodeHeader(header);
  if (headerBytes.byteLength === 0 || headerBytes.byteLength > MAX_HEADER_BYTES) {
    throw new RangeError("envelope header out of bounds");
  }
  const out = new Uint8Array(ENVELOPE_PREFIX_BYTES + headerBytes.byteLength + ciphertext.byteLength);
  out[0] = ENVELOPE_MAGIC_0;
  out[1] = ENVELOPE_MAGIC_1;
  out[2] = PROTOCOL_VERSION;
  out[3] = (headerBytes.byteLength >>> 8) & 0xff;
  out[4] = headerBytes.byteLength & 0xff;
  out.set(headerBytes, ENVELOPE_PREFIX_BYTES);
  out.set(ciphertext, ENVELOPE_PREFIX_BYTES + headerBytes.byteLength);
  return out;
}

/**
 * Parse and validate the routing header of an opaque frame. Reads only the
 * prefix and header region; the ciphertext region is never touched.
 */
export function decodeEnvelopeHeader(frame: ArrayBuffer): HeaderResult {
  if (frame.byteLength > MAX_FRAME_BYTES) return { ok: false, code: "FRAME_TOO_LARGE" };
  if (frame.byteLength < ENVELOPE_PREFIX_BYTES) return { ok: false, code: "MALFORMED_FRAME" };
  const prefix = new Uint8Array(frame, 0, ENVELOPE_PREFIX_BYTES);
  if (prefix[0] !== ENVELOPE_MAGIC_0 || prefix[1] !== ENVELOPE_MAGIC_1 || prefix[2] !== PROTOCOL_VERSION) {
    return { ok: false, code: "MALFORMED_FRAME" };
  }
  const headerLength = ((prefix[3] ?? 0) << 8) | (prefix[4] ?? 0);
  if (headerLength === 0 || headerLength > MAX_HEADER_BYTES) return { ok: false, code: "MALFORMED_FRAME" };
  if (ENVELOPE_PREFIX_BYTES + headerLength > frame.byteLength) return { ok: false, code: "MALFORMED_FRAME" };

  let parsed: unknown;
  try {
    const headerView = new Uint8Array(frame, ENVELOPE_PREFIX_BYTES, headerLength);
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(headerView));
  } catch {
    return { ok: false, code: "MALFORMED_FRAME" };
  }
  return validateHeader(parsed);
}

function validateHeader(value: unknown): HeaderResult {
  const bad = { ok: false, code: "MALFORMED_FRAME" } as const;
  if (typeof value !== "object" || value === null || Array.isArray(value)) return bad;
  const record = value as Record<string, unknown>;
  // Routing metadata only: unknown keys are refused so nothing else rides in the header.
  for (const key of Object.keys(record)) if (!HEADER_KEYS.has(key)) return bad;

  const { v, hostId, deviceId, frameType, holdable, commandId, dedupeKey } = record as {
    v?: unknown;
    hostId?: unknown;
    deviceId?: unknown;
    frameType?: unknown;
    holdable?: unknown;
    commandId?: unknown;
    dedupeKey?: unknown;
  };
  if (v !== PROTOCOL_VERSION) return bad;
  if (typeof hostId !== "string" || !HOST_ID_PATTERN.test(hostId)) return bad;
  if (typeof deviceId !== "string" || !DEVICE_ID_PATTERN.test(deviceId)) return bad;
  if (typeof frameType !== "string" || !(FRAME_TYPES as readonly string[]).includes(frameType)) return bad;
  if (typeof holdable !== "boolean") return bad;
  if (commandId !== undefined && (typeof commandId !== "string" || !COMMAND_ID_PATTERN.test(commandId))) return bad;
  if (dedupeKey !== undefined && (typeof dedupeKey !== "string" || !DEDUPE_KEY_PATTERN.test(dedupeKey))) return bad;

  const type = frameType as FrameType;
  if (holdable) {
    if (!HOLDABLE_FRAME_TYPES.includes(type)) return { ok: false, code: "NOT_HOLDABLE" };
    // Holding requires a dedupe identity so retries collapse.
    if (commandId === undefined && dedupeKey === undefined) return bad;
  }

  const header: FrameHeader = {
    v: PROTOCOL_VERSION,
    hostId,
    deviceId,
    frameType: type,
    holdable,
    ...(commandId !== undefined ? { commandId } : {}),
    ...(dedupeKey !== undefined ? { dedupeKey } : {}),
  };
  return { ok: true, header };
}
