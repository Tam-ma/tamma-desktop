import { CONTRACTS_VERSION, ClientHello, IPC_PROTOCOL_VERSION } from "@tamma/document-contracts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { buildClientHello, DemoTransport } from "../../test/fixtures/demo-transport";
import type { DaemonEvent } from "./types";

describe("DemoTransport", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("builds a contract-valid daemon.hello for the desktop client", () => {
    const hello = buildClientHello(crypto.randomUUID());
    expect(ClientHello.safeParse(hello).success).toBe(true);
    expect(hello.client.kind).toBe("desktop");
  });

  it("negotiates the IPC handshake through @tamma/document-contracts", async () => {
    const info = await new DemoTransport().connect();
    expect(info.source).toBe("tammad");
    expect(info.handshake.outcome).toBe("accepted");
    if (info.handshake.outcome === "accepted") {
      expect(info.handshake.protocol.major).toBe(IPC_PROTOCOL_VERSION.major);
      expect(info.handshake.contracts.major).toBe(CONTRACTS_VERSION.major);
      expect(info.handshake.capabilities).toContain("event.subscribe");
    }
  });

  it("allows exactly one app-level subscription and starts with a snapshot", async () => {
    const t = new DemoTransport();
    const sink = vi.fn();
    await t.subscribe(sink);
    expect(sink.mock.calls[0]?.[0]).toMatchObject({ kind: "snapshot" });
    await expect(t.subscribe(vi.fn())).rejects.toThrow(/single/);
  });

  it("mirrors a direct steer silently without starting an orc turn", async () => {
    const t = new DemoTransport({ replyDelayMs: 10 });
    const events: DaemonEvent[] = [];
    await t.subscribe((e) => events.push(e));
    const receipt = await t.request("daemon_call", { op: { op: "orc_steer_mirror", project_id: "tamma-desktop", sub_thread_id: "st-kimi", text: "widen to 33 ms" } });
    expect(receipt).toMatchObject({ state: "committed" });
    vi.advanceTimersByTime(10);
    const mirrored = events.find((e) => e.kind === "steer.mirrored");
    expect(mirrored).toMatchObject({ projectId: "tamma-desktop", card: { agent: "kimi", silent: true, orcTokens: 0 } });
  });

  it("is not silent when the user explicitly addresses @orc", async () => {
    const t = new DemoTransport({ replyDelayMs: 10 });
    const events: DaemonEvent[] = [];
    await t.subscribe((e) => events.push(e));
    await t.request("daemon_call", { op: { op: "orc_steer_mirror", project_id: "tamma-desktop", sub_thread_id: "st-kimi", text: "@orc please re-plan" } });
    vi.advanceTimersByTime(10);
    const mirrored = events.find((e) => e.kind === "steer.mirrored");
    expect(mirrored?.kind === "steer.mirrored" && mirrored.card.silent).toBe(false);
  });

  it("denies invalid autonomy values instead of clamping them", async () => {
    const t = new DemoTransport();
    await expect(t.request("daemon_call", { op: {op:"governance_dial_set", value:-1} })).rejects.toThrow();
    await expect(t.request("daemon_call", { op: {op:"governance_dial_set", value:101} })).rejects.toThrow();
    expect(await t.request("daemon_call", {op:{op:"governance_dial_set", value:0}})).toMatchObject({value:0});
    expect(await t.request("daemon_call", {op:{op:"governance_dial_set", value:80}})).toMatchObject({value:80});
  });

  it("refuses native-only commands honestly in a browser session", async () => {
    await expect(new DemoTransport().request("quit_ui", {})).rejects.toMatchObject({ code: "DEMO.NATIVE_UNAVAILABLE" });
  });
});
