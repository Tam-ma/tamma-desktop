import { expect, it } from "vitest";
import { toArrayBuffer } from "../src/bytes.js";
import { encodeEnvelope, decodeEnvelopeHeader } from "../src/envelope.js";
import { FRAME_TYPES, type FrameType } from "../src/protocol.js";
import { QUEUE_STATES, canTransition, type QueueState } from "../src/queue.js";

const successors: Record<QueueState, readonly QueueState[]> = {
  "queued-local": ["sending", "superseded", "failed"],
  sending: ["queued-local", "delivered", "acked", "failed"],
  delivered: ["acked", "failed"],
  failed: ["queued-local"],
  acked: [],
  superseded: [],
};

it.each(QUEUE_STATES)("checks every destination from %s", (from) => {
  expect(QUEUE_STATES.filter((to) => canTransition(from, to)).sort()).toEqual([...successors[from]].sort());
});

const allowsHold = {
  command: true, prompt: true, webhook: true, response: false, event: false, stream: false, pairing: false,
} satisfies Record<FrameType, boolean>;

it.each(FRAME_TYPES)("reads %s routing headers with the correct hold policy", (frameType) => {
  for (const holdable of [false, true]) {
    const header = { v: 1, hostId: "a".repeat(16), deviceId: "b".repeat(8), commandId: "c".repeat(8), frameType, holdable } as const;
    const frame = encodeEnvelope(header, new Uint8Array([4, 8]));
    expect(decodeEnvelopeHeader(toArrayBuffer(frame))).toEqual(
      holdable && !allowsHold[frameType] ? { ok: false, code: "NOT_HOLDABLE" } : { ok: true, header },
    );
  }
});
