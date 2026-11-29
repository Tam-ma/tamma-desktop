import { describe, expect, it } from "vitest";

// The relay's own verifier and envelope parser: the phone's output must pass them unmodified.
import { verifyDpopProof } from "@tamma/saqr-protocol/dpop";
import { decodeEnvelopeHeader } from "@tamma/saqr-protocol/envelope";

import { DemoHost } from "../src/app/demoHost";
import { DEMO_DEVICE_ID, DEMO_HOST_ID, demoProjections } from "../src/app/fixtures";
import { CommandClient, CommandNotAllowedError } from "../src/commands/client";
import { createDpopProof } from "../src/commands/dpop";
import type { CommandEnvelope, SendOutcome } from "../src/commands/kinds";
import { COMMAND_ID_PATTERN, DEVICE_ID_PATTERN, HOST_ID_PATTERN, MAX_FRAME_BYTES, type FrameHeader } from "../src/contracts/relay";
import { fromUtf8, utf8 } from "../src/core/bytes";
import { createUuidV7, UUID_V7_PATTERN, uuidV7Timestamp } from "../src/core/uuidv7";
import { FrameTooLargeError, headerFor, sealCommand, SealedFrameChannel, type FrameReply, type FrameTransport } from "../src/transport/sealedChannel";
import { aeadCipher, es256Signer, fakeClock, seededRandomBytes } from "./support/doubles";

const toBuffer = (u8: Uint8Array) => u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength) as ArrayBuffer;

describe("UUIDv7 command ids", () => {
  it("are RFC 9562 v7, embed the clock, and are valid relay command ids", () => {
    const clock = fakeClock();
    const next = createUuidV7(clock.now, seededRandomBytes());
    const id = next();
    expect(id).toMatch(UUID_V7_PATTERN);
    expect(id).toMatch(COMMAND_ID_PATTERN);
    expect(uuidV7Timestamp(id)).toBe(clock.now());
  });

  it("sort in creation order within one millisecond and never go backwards", () => {
    const clock = fakeClock();
    const next = createUuidV7(clock.now, seededRandomBytes(5));
    const ids = Array.from({ length: 500 }, () => next());
    clock.advance(-10_000); // clock steps back
    ids.push(next());
    expect([...ids].sort()).toEqual(ids);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

describe("DPoP proofs", () => {
  it("are accepted by the relay's verifier (ES256, htm/htu/iat/jti)", async () => {
    const signer = await es256Signer();
    const now = Date.now();
    const url = "wss://relay.example/v1/hosts/host_demo_0123456789abcdef/device";
    const proof = await createDpopProof(signer, { method: "get", url, nowMs: now, jti: "0190f0e2-aaaa-7bbb-8ccc-0123456789ab" });
    const result = await verifyDpopProof(proof, { method: "GET", url, now, maxAgeMs: 300_000, maxFutureSkewMs: 60_000 });
    expect(result.ok).toBe(true);
    if (result.ok) expect(result.proof.jkt).toMatch(/^[A-Za-z0-9_-]{43}$/);

    const wrongUrl = await verifyDpopProof(proof, { method: "GET", url: "wss://relay.example/v1/other", now, maxAgeMs: 300_000, maxFutureSkewMs: 60_000 });
    expect(wrongUrl).toEqual({ ok: false, failure: "htu_mismatch" });
    const stale = await verifyDpopProof(proof, { method: "GET", url, now: now + 600_000, maxAgeMs: 300_000, maxFutureSkewMs: 60_000 });
    expect(stale).toEqual({ ok: false, failure: "stale" });
  });
});

describe("command client", () => {
  const identity = { hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID };

  it("builds CAS-guarded, UUIDv7-tagged envelopes on the allowlist only", () => {
    const clock = fakeClock();
    const client = new CommandClient({ identity, channel: { send: async () => ({ kind: "unreachable", reason: "x" }) }, newId: createUuidV7(clock.now, seededRandomBytes()), now: clock.now });
    const env = client.build("decision.respond", { decisionId: "d", response: { action: "approve" }, acknowledgedAlwaysEscalate: false }, { expectedRevision: 3 });
    expect(env).toMatchObject({ v: 1, kind: "decision.respond", expectedRevision: 3, surface: "mobile", hostId: DEMO_HOST_ID });
    expect(env.commandId).toMatch(UUID_V7_PATTERN);
    expect(() => client.build("pty.write" as never, {} as never)).toThrow(CommandNotAllowedError);
    expect(() => client.build("terminal.attach" as never, {} as never)).toThrow(CommandNotAllowedError);
  });

  it("returns the original receipt on replay without touching the wire again", async () => {
    const clock = fakeClock();
    const host = new DemoHost(demoProjections(clock.now()), clock.now);
    let wire = 0;
    const client = new CommandClient({
      identity,
      channel: { send: (e) => ((wire += 1), host.send(e)) },
      newId: createUuidV7(clock.now, seededRandomBytes()),
      now: clock.now,
    });
    const env = client.build("policy.dial.set", { value: 90 });
    const first = await client.send(env);
    const second = await client.send(env);
    expect(second).toEqual(first);
    expect(wire).toBe(1);
    expect(host.executions.get(env.commandId)).toBe(1);
  });

  it("maps a throwing channel to an honest unreachable outcome", async () => {
    const clock = fakeClock();
    const client = new CommandClient({ identity, channel: { send: async () => { throw new Error("socket reset"); } }, newId: createUuidV7(clock.now, seededRandomBytes()), now: clock.now });
    expect(await client.send(client.build("workflow.stop", { workflowId: "wf" }))).toEqual({ kind: "unreachable", reason: "socket reset" });
  });
});

describe("sealed E2EE frames", () => {
  const clock = fakeClock();
  const client = new CommandClient({
    identity: { hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID },
    channel: { send: async () => ({ kind: "unreachable", reason: "unused" }) },
    newId: createUuidV7(clock.now, seededRandomBytes(9)),
    now: clock.now,
  });
  const CANARY = "CANARY-prompt-text-7f3a";
  const promptEnv = () => client.build("orc.prompt", { threadId: "thread-retry", text: CANARY, mode: "queue", source: "keyboard" });

  it("produce envelopes the relay parses, with routing metadata only", async () => {
    const cipher = await aeadCipher();
    const env = promptEnv();
    const frame = await sealCommand(env, cipher);
    const parsed = decodeEnvelopeHeader(toBuffer(frame));
    expect(parsed).toEqual({ ok: true, header: { v: 1, hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID, frameType: "prompt", holdable: true, commandId: env.commandId } });
    expect(HOST_ID_PATTERN.test(DEMO_HOST_ID) && DEVICE_ID_PATTERN.test(DEMO_DEVICE_ID)).toBe(true);
    // ciphertext never carries the prompt
    expect(Buffer.from(frame).includes(Buffer.from(CANARY))).toBe(false);
  });

  it("decision verdicts are never relay-holdable; prompts are", () => {
    const decision = client.build("decision.respond", { decisionId: "d", response: { action: "approve" }, acknowledgedAlwaysEscalate: false });
    expect(headerFor(decision)).toMatchObject({ frameType: "command", holdable: false });
    expect(headerFor(promptEnv())).toMatchObject({ frameType: "prompt", holdable: true });
  });

  it("binds the routing header as AAD: a re-routed frame fails to open", async () => {
    const cipher = await aeadCipher();
    const env = promptEnv();
    const header = headerFor(env);
    const sealed = await cipher.seal(utf8(JSON.stringify(env)), utf8(JSON.stringify(header)));
    const rerouted: FrameHeader = { ...header, deviceId: "device_attacker_01" };
    await expect(cipher.open(sealed, utf8(JSON.stringify(rerouted)))).rejects.toThrow();
    expect(JSON.parse(fromUtf8(await cipher.open(sealed, utf8(JSON.stringify(header)))))).toMatchObject({ commandId: env.commandId });
  });

  it("refuses an oversize frame up front instead of failing after send", async () => {
    const cipher = await aeadCipher();
    const big = client.build("orc.prompt", { threadId: "t", text: "x".repeat(MAX_FRAME_BYTES), mode: "queue", source: "share" });
    await expect(sealCommand(big, cipher)).rejects.toBeInstanceOf(FrameTooLargeError);
  });

  it("round-trips through a host over the sealed channel, DPoP-checked by the relay verifier", async () => {
    const cipher = await aeadCipher();
    const signer = await es256Signer();
    const host = new DemoHost(demoProjections(clock.now()), clock.now);
    const seen: { proofOk: boolean; header: FrameHeader | null }[] = [];
    const transport: FrameTransport = {
      endpointUrl: "wss://relay.example/v1/hosts/host_demo_0123456789abcdef/device",
      async request(frame, proof): Promise<FrameReply> {
        const parsed = decodeEnvelopeHeader(toBuffer(frame));
        const check = await verifyDpopProof(proof, { method: "POST", url: this.endpointUrl, now: Date.now(), maxAgeMs: 300_000, maxFutureSkewMs: 60_000 });
        seen.push({ proofOk: check.ok, header: parsed.ok ? parsed.header : null });
        if (!parsed.ok) return { kind: "unreachable", reason: parsed.code };
        // host side: decrypt with the session key, execute, encrypt the receipt back
        const headerLen = (frame[3]! << 8) | frame[4]!;
        const aad = utf8(JSON.stringify(parsed.header));
        const env = JSON.parse(fromUtf8(await cipher.open(frame.slice(5 + headerLen), aad))) as CommandEnvelope;
        const outcome: SendOutcome = await host.send(env);
        if (outcome.kind !== "receipt") return { kind: "unreachable", reason: "no receipt" };
        const replyHeader: FrameHeader = { ...parsed.header, frameType: "response", holdable: false };
        return { kind: "frame", header: replyHeader, ciphertext: await cipher.seal(utf8(JSON.stringify(outcome.receipt)), utf8(JSON.stringify(replyHeader))) };
      },
    };
    const channel = new SealedFrameChannel({
      identity: { hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID },
      cipher,
      signer,
      transport: () => transport,
      newId: createUuidV7(clock.now, seededRandomBytes(21)),
      now: () => Date.now(),
    });
    const env = promptEnv();
    const outcome = await channel.send(env);
    expect(outcome).toMatchObject({ kind: "receipt", receipt: { status: "applied", commandId: env.commandId } });
    expect(seen).toEqual([{ proofOk: true, header: expect.objectContaining({ commandId: env.commandId, frameType: "prompt" }) }]);
    expect(host.state.threads.find((t) => t.id === "thread-retry")!.messages.at(-1)).toMatchObject({ text: CANARY, commandId: env.commandId });
  });

  it("reports offline without a route", async () => {
    const channel = new SealedFrameChannel({
      identity: { hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID },
      cipher: await aeadCipher(),
      signer: await es256Signer(),
      transport: () => null,
      newId: createUuidV7(clock.now, seededRandomBytes(22)),
      now: clock.now,
    });
    expect(await channel.send(promptEnv())).toEqual({ kind: "unreachable", reason: "offline" });
  });
});
