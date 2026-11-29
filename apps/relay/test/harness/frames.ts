import { encodeEnvelope, type FrameHeader } from "@tamma/saqr-protocol/envelope";
import type { FrameType } from "@tamma/saqr-protocol/protocol";

/**
 * Stand-in "ciphertext": random bytes with an embedded ASCII canary. The relay
 * must treat it as opaque, so if the canary ever shows up in logs, control
 * messages or non-body state, the relay inspected or leaked content.
 */
export function fakeCiphertext(canary: string, padding = 64): Uint8Array {
  const random = new Uint8Array(padding);
  for (let offset = 0; offset < padding; offset += 65_536) {
    crypto.getRandomValues(random.subarray(offset, Math.min(padding, offset + 65_536)));
  }
  const marker = new TextEncoder().encode(canary);
  const out = new Uint8Array(random.byteLength * 2 + marker.byteLength);
  out.set(random, 0);
  out.set(marker, random.byteLength);
  out.set(random, random.byteLength + marker.byteLength);
  return out;
}

export interface FrameSpec {
  readonly hostId: string;
  readonly deviceId: string;
  readonly frameType: FrameType;
  readonly holdable?: boolean;
  readonly commandId?: string;
  readonly dedupeKey?: string;
}

export function makeFrame(spec: FrameSpec, ciphertext: Uint8Array): ArrayBuffer {
  const header: FrameHeader = {
    v: 1,
    hostId: spec.hostId,
    deviceId: spec.deviceId,
    frameType: spec.frameType,
    holdable: spec.holdable ?? false,
    ...(spec.commandId !== undefined ? { commandId: spec.commandId } : {}),
    ...(spec.dedupeKey !== undefined ? { dedupeKey: spec.dedupeKey } : {}),
  };
  const bytes = encodeEnvelope(header, ciphertext);
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

let commandCounter = 0;
/** A UUIDv7-shaped-enough command id (base64url-safe, unique per run). */
export function commandId(label = "cmd"): string {
  commandCounter += 1;
  return `${label}-${commandCounter.toString().padStart(6, "0")}-${Math.random().toString(36).slice(2, 8)}`;
}

export function bytesEqual(a: ArrayBuffer, b: ArrayBuffer): boolean {
  if (a.byteLength !== b.byteLength) return false;
  const x = new Uint8Array(a);
  const y = new Uint8Array(b);
  for (let i = 0; i < x.length; i += 1) if (x[i] !== y[i]) return false;
  return true;
}

export function containsAscii(haystack: ArrayBuffer, needle: string): boolean {
  return Buffer.from(haystack).includes(Buffer.from(needle, "ascii"));
}
