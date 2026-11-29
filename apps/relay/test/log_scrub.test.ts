/**
 * AC11 — observability without content: canary markers planted in ciphertext
 * never appear in logs, console output, control messages, wake payloads,
 * diagnostics or DO state — anywhere except the held ciphertext itself.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { HOLD_TTL_MS, MAX_FRAME_BYTES } from "@tamma/saqr-protocol/protocol";
import { makeFrame } from "./harness/frames.js";
import { makeKey } from "./harness/keys.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

const CANARIES = [
  "CANARY-PROMPT-refactor-the-payments-service",
  "CANARY-DIFF-+const placeholder = 'canary-value'",
  "CANARY-TOKEN-not-a-real-credential-0000",
] as const;

describe("AC11 log scrub with planted canaries", () => {
  const consoleOutput: string[] = [];
  beforeEach(() => {
    for (const method of ["log", "info", "warn", "error", "debug"] as const) {
      vi.spyOn(console, method).mockImplementation((...args: unknown[]) => {
        consoleOutput.push(args.map(String).join(" "));
      });
    }
  });
  afterEach(() => {
    vi.restoreAllMocks();
    consoleOutput.length = 0;
  });

  it("canaries appear only in held ciphertext — never in logs, controls, diagnostics, wakes or other state", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "apns:ref-scrub", wakeCode: "wk_scrub_00001" });
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");

    // Exercise every path: held, duplicate, malformed, oversize, rate-limited, refused, expired, delivered.
    for (const canary of CANARIES) await phone.send(deviceFrame(s, "phone-001", { canary }).frame);
    const dup = deviceFrame(s, "phone-001", { canary: CANARIES[0] });
    await phone.send(dup.frame);
    await phone.send(deviceFrame(s, "phone-001", { canary: CANARIES[1], commandId: dup.commandId }).frame);
    const truncated = new Uint8Array(deviceFrame(s, "phone-001", { canary: CANARIES[2] }).frame).slice(0, 40);
    await phone.send(truncated);
    const oversize = new Uint8Array(MAX_FRAME_BYTES + 10);
    oversize.set(new TextEncoder().encode(CANARIES[0]), 1000);
    await phone.send(oversize);
    await phone.sendControl({ t: "hold.query", dedupeKeys: [dup.commandId] }); // routing metadata only
    await phone.send(deviceFrame(s, "phone-001", { canary: CANARIES[2], holdable: false, frameType: "stream" }).frame);

    // Non-body state while frames are held: canaries must be confined to the body column.
    const heldState = JSON.stringify(h.dumpState(s.hostId, false));
    for (const c of CANARIES) expect(heldState).not.toContain(c);
    const withBodies = JSON.stringify(h.dumpState(s.hostId, true));
    expect(CANARIES.some((c) => withBodies.includes(c))).toBe(true); // sanity: the canary really was stored as ciphertext

    const host = await reconnectHost(s);
    await host.sendControl({ t: "ack", acks: [{ deviceId: "phone-001", dedupeKey: dup.commandId }] });
    await host.sendControl({ t: "diag.query" });
    await host.close();
    await h.advance(HOLD_TTL_MS + 1); // the rest expire

    // Pairing path too.
    const pairingKey = await makeKey();
    const host2 = await reconnectHost(s);
    await host2.sendControl({ t: "pairing.open", pairingHandle: "pairing-handle-scrub-000001", ttlMs: 60_000 });
    const provisional = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: pairingKey, pairingHandle: "pairing-handle-scrub-000001" });
    await provisional.send(makeFrame({ hostId: s.hostId, deviceId: pairingKey.jkt, frameType: "pairing" }, new TextEncoder().encode(CANARIES[0])));

    const surfaces: Record<string, string> = {
      logs: JSON.stringify(h.logs),
      console: consoleOutput.join("\n"),
      wakes: JSON.stringify(h.wakes),
      counters: JSON.stringify(h.counters(s.hostId)),
      state: JSON.stringify(h.dumpState(s.hostId, true)), // bodies included: by now all ciphertext is purged
      phoneControls: phone.received.filter((m) => typeof m === "string").join("\n"),
      hostControls: [...host.received, ...host2.received].filter((m) => typeof m === "string").join("\n"),
      pairingControls: provisional.received.filter((m) => typeof m === "string").join("\n"),
    };
    for (const [surface, text] of Object.entries(surfaces)) {
      for (const canary of CANARIES) expect(text, `${surface} leaked ${canary}`).not.toContain(canary);
    }
    // Sanity: the paths above really ran.
    expect(h.logs.length).toBeGreaterThan(10);
    expect(h.wakes).toHaveLength(1);
    expect(h.heldRows(s.hostId).every((r) => r.has_body === 0)).toBe(true);
  });

  it("log records carry only numbers, booleans and closed enums (no free-form strings)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { canary: CANARIES[0] }).frame);
    await phone.send(new Uint8Array([9, 9, 9, 9, 9, 9]));
    const allowedStrings = new Set([
      "host", "device", "pairing",
      "command", "prompt", "webhook", "response", "event", "stream",
    ]);
    for (const { fields } of h.logs) {
      for (const [key, value] of Object.entries(fields ?? {})) {
        if (typeof value === "string") {
          if (key === "code") expect(value).toMatch(/^[A-Z_]+$/);
          else expect(allowedStrings.has(value), `${key}=${value}`).toBe(true);
        } else {
          expect(["number", "boolean"]).toContain(typeof value);
        }
      }
    }
  });
});
