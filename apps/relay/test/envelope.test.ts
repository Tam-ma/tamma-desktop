import { describe, expect, it } from "vitest";

import { decodeEnvelopeHeader, encodeEnvelope, ENVELOPE_PREFIX_BYTES } from "@tamma/saqr-protocol/envelope";
import { MAX_FRAME_BYTES, MAX_HEADER_BYTES } from "@tamma/saqr-protocol/protocol";
import { fakeCiphertext, makeFrame } from "./harness/frames.js";

const HOST = "host-aaaaaaaaaaaaaaaa";
const DEVICE = "device-0001";

describe("opaque envelope v1", () => {
  it("round-trips the routing header and leaves ciphertext untouched", () => {
    const ciphertext = fakeCiphertext("CANARY-envelope");
    const frame = makeFrame({ hostId: HOST, deviceId: DEVICE, frameType: "command", holdable: true, commandId: "cmd-00000001" }, ciphertext);
    const decoded = decodeEnvelopeHeader(frame);
    expect(decoded).toEqual({
      ok: true,
      header: { v: 1, hostId: HOST, deviceId: DEVICE, frameType: "command", holdable: true, commandId: "cmd-00000001" },
    });
    const tail = new Uint8Array(frame).slice(frame.byteLength - ciphertext.byteLength);
    expect(Buffer.from(tail).equals(Buffer.from(ciphertext))).toBe(true);
  });

  it("refuses unknown header keys so nothing but routing metadata rides in the header", () => {
    const header = new TextEncoder().encode(
      JSON.stringify({ v: 1, hostId: HOST, deviceId: DEVICE, frameType: "event", holdable: false, title: "secret" }),
    );
    const frame = new Uint8Array(ENVELOPE_PREFIX_BYTES + header.byteLength);
    frame.set([0x54, 0x52, 1, header.byteLength >> 8, header.byteLength & 0xff]);
    frame.set(header, ENVELOPE_PREFIX_BYTES);
    expect(decodeEnvelopeHeader(frame.buffer)).toEqual({ ok: false, code: "MALFORMED_FRAME" });
  });

  it("refuses bad magic, versions, truncated headers and oversize frames", () => {
    expect(decodeEnvelopeHeader(new Uint8Array([1, 2, 3]).buffer).ok).toBe(false);
    const good = new Uint8Array(makeFrame({ hostId: HOST, deviceId: DEVICE, frameType: "event" }, new Uint8Array(4)));
    const badMagic = good.slice();
    badMagic[0] = 0;
    expect(decodeEnvelopeHeader(badMagic.buffer).ok).toBe(false);
    const badVersion = good.slice();
    badVersion[2] = 2;
    expect(decodeEnvelopeHeader(badVersion.buffer).ok).toBe(false);
    expect(decodeEnvelopeHeader(good.slice(0, 12).buffer).ok).toBe(false);
    expect(decodeEnvelopeHeader(new ArrayBuffer(MAX_FRAME_BYTES + 1))).toEqual({ ok: false, code: "FRAME_TOO_LARGE" });
  });

  it("only allows holding for commands, prompts and webhooks, and requires a dedupe identity", () => {
    const stream = makeFrame({ hostId: HOST, deviceId: DEVICE, frameType: "stream", holdable: true, commandId: "cmd-00000002" }, new Uint8Array(1));
    expect(decodeEnvelopeHeader(stream)).toEqual({ ok: false, code: "NOT_HOLDABLE" });
    const noKey = makeFrame({ hostId: HOST, deviceId: DEVICE, frameType: "prompt", holdable: true }, new Uint8Array(1));
    expect(decodeEnvelopeHeader(noKey)).toEqual({ ok: false, code: "MALFORMED_FRAME" });
    const webhook = makeFrame({ hostId: HOST, deviceId: DEVICE, frameType: "webhook", holdable: true, dedupeKey: "hook:delivery-1" }, new Uint8Array(1));
    expect(decodeEnvelopeHeader(webhook).ok).toBe(true);
  });

  it("bounds the header size", () => {
    expect(() =>
      encodeEnvelope(
        { v: 1, hostId: "h".repeat(MAX_HEADER_BYTES), deviceId: DEVICE, frameType: "event", holdable: false },
        new Uint8Array(0),
      ),
    ).toThrow(RangeError);
  });
});
