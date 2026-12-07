/**
 * Desktop peer messages (issue #143): the addressing the relay accepts and rejects.
 *
 * A desktop sends a peer message to another computer as the device it was paired as on that
 * computer: it connects to the *other* computer's mailbox (`role=device`) and addresses the
 * frame `hostId = that mailbox`, `deviceId = its own paired device id`, holdable, deduped by
 * command id. Pushing the frame up its own host socket is refused: `ROUTING_MISMATCH` when it
 * names another mailbox, `NOT_HOLDABLE` when it asks its own mailbox to hold it.
 */
import { describe, expect, it } from "vitest";

import { bytesEqual } from "./harness/frames.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

/** Two computers; A is paired onto B as device `peer-a-on-b`. */
async function pairedComputers() {
  const h = new RelayHarness();
  const a = await startHost(h);
  const b = await startHost(h);
  await registerDevice(b, "peer-a-on-b");
  return { h, a, b };
}

function peerMessage(mailbox: { hostId: string }, deviceId: string, commandId = "0190f000-0000-7000-8000-0000000000aa") {
  return deviceFrame(mailbox, deviceId, { commandId, dedupeKey: commandId, frameType: "command", holdable: true });
}

describe("desktop peer addressing", () => {
  it("accepts a peer message sent as the paired device to the other computer's mailbox and delivers it live", async () => {
    const { b } = await pairedComputers();
    const sender = await connectDevice(b, "peer-a-on-b");
    const msg = peerMessage(b, "peer-a-on-b");
    await sender.send(msg.frame);

    expect(sender.errors()).toEqual([]);
    const receipt = sender.lastControl("hold.receipt");
    expect(receipt).toMatchObject({ state: "held", forwarded: true, commandId: msg.commandId, dedupeKey: msg.commandId });
    expect(b.host.frames()).toHaveLength(1);
    expect(bytesEqual(b.host.frames()[0] as ArrayBuffer, msg.frame)).toBe(true);

    // B acks and answers with the sealed receipt; it reaches only the sender.
    await b.host.sendControl({ t: "ack", acks: [{ deviceId: "peer-a-on-b", dedupeKey: msg.commandId }] });
    const reply = deviceFrame(b, "peer-a-on-b", { holdable: false, frameType: "response", commandId: msg.commandId });
    await b.host.send(reply.frame);
    expect(sender.frames()).toHaveLength(1);
    expect(bytesEqual(sender.frames()[0] as ArrayBuffer, reply.frame)).toBe(true);
  });

  it("holds a peer message while the other computer is offline and collapses retries onto it", async () => {
    const { h, b } = await pairedComputers();
    await b.host.close();
    const sender = await connectDevice(b, "peer-a-on-b");
    const msg = peerMessage(b, "peer-a-on-b");
    await sender.send(msg.frame);
    expect(sender.lastControl("hold.receipt")).toMatchObject({ state: "held", forwarded: false, duplicate: false });

    // A retry with the same command id is the same held frame, not a second copy.
    await sender.send(msg.frame);
    expect(sender.lastControl("hold.receipt")).toMatchObject({ state: "held", duplicate: true });
    expect(h.heldRows(b.hostId)).toHaveLength(1);
    expect(sender.errors()).toEqual([]);
  });

  it("reports an already delivered peer message on a later retry", async () => {
    const { b } = await pairedComputers();
    const sender = await connectDevice(b, "peer-a-on-b");
    const msg = peerMessage(b, "peer-a-on-b");
    await sender.send(msg.frame);
    await b.host.sendControl({ t: "ack", acks: [{ deviceId: "peer-a-on-b", dedupeKey: msg.commandId }] });
    await sender.send(msg.frame);
    expect(sender.lastControl("hold.receipt")).toMatchObject({ state: "delivered", duplicate: true });
  });

  it("rejects a peer message pushed up the sender's own host socket addressed to the other computer", async () => {
    const { a, b } = await pairedComputers();
    const msg = peerMessage(b, "peer-a-on-b");
    await a.host.send(msg.frame);
    expect(a.host.errors().map((e) => e.code)).toEqual(["ROUTING_MISMATCH"]);
    expect(a.host.lastControl("error").ref).toMatchObject({ commandId: msg.commandId });
    expect(b.host.frames()).toHaveLength(0);
  });

  it("refuses to hold a frame a host sends to its own mailbox", async () => {
    const { a } = await pairedComputers();
    const msg = peerMessage(a, "peer-a-on-b");
    await a.host.send(msg.frame);
    expect(a.host.errors().map((e) => e.code)).toEqual(["NOT_HOLDABLE"]);
    expect(a.host.lastControl("error").ref).toMatchObject({ commandId: msg.commandId, deviceId: "peer-a-on-b" });
  });

  it("rejects a peer message addressed to another mailbox than the one it arrived at", async () => {
    const { h, a, b } = await pairedComputers();
    const sender = await connectDevice(b, "peer-a-on-b");
    await sender.send(peerMessage(a, "peer-a-on-b").frame);
    expect(sender.errors().map((e) => e.code)).toEqual(["ROUTING_MISMATCH"]);
    expect(h.heldRows(b.hostId)).toHaveLength(0);
    expect(b.host.frames()).toHaveLength(0);
  });

  it("rejects a peer message that names a device other than the paired one", async () => {
    const { h, b } = await pairedComputers();
    await registerDevice(b, "someone-elses-phone");
    const sender = await connectDevice(b, "peer-a-on-b");
    await sender.send(peerMessage(b, "someone-elses-phone").frame);
    expect(sender.errors().map((e) => e.code)).toEqual(["ROUTING_MISMATCH"]);
    expect(h.heldRows(b.hostId)).toHaveLength(0);
  });

  it("refuses the connection when the other computer has not approved the sending device", async () => {
    const { h, b } = await pairedComputers();
    const result = await h.connect({ role: "device", hostId: b.hostId, key: b.devices.get("peer-a-on-b")!, deviceId: "not-paired-desktop" });
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.code).toBe("DEVICE_UNKNOWN");
  });
});
