import { expect, it } from "vitest";
import { toArrayBuffer, utf8 } from "../src/bytes.js";
import { decodeEnvelopeHeader, encodeEnvelope, type FrameHeader } from "../src/envelope.js";
import { parseSealedFrame, SEALED_PREFIX_BYTES } from "../src/sealed.js";
import { buildRelayHint, parseRelayHint } from "../src/relay-hint.js";

const header: FrameHeader = { v: 1, hostId: "host_example_012345", deviceId: "device_01", frameType: "command", holdable: false };

function wire(text: string): ArrayBuffer {
  const bytes = utf8(text);
  const frame = new Uint8Array(5 + bytes.length);
  frame.set([0x54, 0x52, 1, bytes.length >> 8, bytes.length & 255]);
  frame.set(bytes, 5);
  return frame.buffer;
}

it.each([
  { v: 2 }, { hostId: null }, { hostId: "" }, { deviceId: 1 }, { deviceId: "bad" },
  { frameType: false }, { frameType: "unknown" }, { holdable: null }, { commandId: 1 },
  { commandId: "short" }, { dedupeKey: {} }, { dedupeKey: "short" },
])("reports malformed routing metadata for %j", change => {
  expect(decodeEnvelopeHeader(wire(JSON.stringify({ ...header, ...change })))).toEqual({ ok: false, code: "MALFORMED_FRAME" });
});

it.each(["null", "[]", "{"])("refuses non-object routing headers", text => {
  expect(decodeEnvelopeHeader(wire(text))).toEqual({ ok: false, code: "MALFORMED_FRAME" });
});

it("distinguishes malformed sealed data from a malformed outer routing envelope", () => {
  expect(parseSealedFrame(new Uint8Array(1))).toEqual({ ok: false, code: "MALFORMED_FRAME" });
  const body = new Uint8Array(SEALED_PREFIX_BYTES + 16);
  body.set([0x54, 0x53, 1, 1]);
  for (const [offset, invalid] of [[0, 0], [1, 0], [2, 2], [3, 0], [8, 255]] as const) {
    const copy = body.slice();
    copy[offset] = invalid;
    expect(parseSealedFrame(encodeEnvelope(header, copy))).toEqual({ ok: false, code: "ENVELOPE_MALFORMED" });
  }
  expect(decodeEnvelopeHeader(toArrayBuffer(encodeEnvelope(header, body)))).toEqual({ ok: true, header });
});

it("refuses incomplete, malformed or wrongly addressed relay hints", () => {
  const origin = "https://relay.example";
  const handle = "pairing_handle_12345";
  expect(() => buildRelayHint(origin, "", handle)).toThrow("invalid hostId");
  expect(() => buildRelayHint(origin, header.hostId, "")).toThrow("invalid pairingHandle");
  const hint = buildRelayHint(origin, header.hostId, handle);
  for (const value of [null, 1, {}, { ...hint, v: 2 }, { ...hint, pairingHandle: 5 }, { ...hint, pairingHandle: "s" },
    ...["bad", "wss://relay.example/v1/hosts/s/connect", "wss://relay.example/wrong", hint.url + "?q", hint.url + "#part"].map(url => ({ ...hint, url })),
  ]) expect(parseRelayHint(value)).toBeNull();
});

it("rejects an empty routing header before key derivation and preserves an absent dedupe identity", async () => {
  const { dedupeKeyOf } = await import("../src/envelope.js");
  const { openEnvelope } = await import("../src/sealed.js");
  expect(dedupeKeyOf(header)).toBeNull();
  const frame = new Uint8Array(wire(""));
  const unavailable = () => { throw new Error("unexpected cipher call"); };
  expect(await openEnvelope({ seal: unavailable, open: unavailable }, new Uint8Array(0), frame, 0))
    .toEqual({ ok: false, code: "MALFORMED_FRAME" });
});
