/**
 * RFC 9562 UUIDv7 command ids (MOBILE-REMOTE §5: "stable UUIDv7 IDs").
 *
 * Layout: 48-bit Unix-ms timestamp · version 7 · 12-bit monotonic sequence ·
 * variant 0b10 · 62 random bits. The sequence makes ids generated within the
 * same millisecond sort in creation order, and a clock that steps backwards
 * never produces an id that sorts before an earlier one.
 *
 * Every id is a valid relay `commandId` (`COMMAND_ID_PATTERN`: 36 chars of
 * hex + hyphens), so it doubles as the relay dedupe key.
 */

export type RandomBytes = (length: number) => Uint8Array;

export const UUID_V7_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

const MAX_SEQ = 0xfff;

export function createUuidV7(now: () => number, randomBytes: RandomBytes): () => string {
  let lastMs = -1;
  let seq = 0;
  return () => {
    let ms = Math.max(Math.floor(now()), lastMs);
    const rand = randomBytes(10);
    if (ms === lastMs) {
      seq += 1;
      if (seq > MAX_SEQ) {
        // Sequence exhausted inside one millisecond: borrow the next one.
        ms += 1;
        seq = 0;
      }
    } else {
      // Start low (11 bits) so a burst inside one ms has headroom to count up.
      seq = (((rand[0] ?? 0) << 3) | ((rand[1] ?? 0) >> 5)) & 0x7ff;
    }
    lastMs = ms;

    const bytes = new Uint8Array(16);
    let t = ms;
    for (let i = 5; i >= 0; i -= 1) {
      bytes[i] = t % 256;
      t = Math.floor(t / 256);
    }
    bytes[6] = 0x70 | (seq >> 8);
    bytes[7] = seq & 0xff;
    bytes[8] = 0x80 | ((rand[2] ?? 0) & 0x3f);
    for (let i = 9; i < 16; i += 1) bytes[i] = rand[i - 6] ?? 0;

    const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  };
}

/** The embedded Unix-ms timestamp of a UUIDv7. */
export function uuidV7Timestamp(id: string): number {
  if (!UUID_V7_PATTERN.test(id)) throw new TypeError("not a UUIDv7");
  return Number.parseInt(id.slice(0, 8) + id.slice(9, 13), 16);
}
