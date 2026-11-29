/** Shared scenario helpers: a host with an allowlisted device or two. */
import type { FrameType } from "@tamma/saqr-protocol/protocol";
import { commandId, fakeCiphertext, makeFrame } from "./frames.js";
import { makeKey, type TestKey } from "./keys.js";
import type { RelayHarness, TestClient } from "./runtime.js";

export interface HostSetup {
  readonly harness: RelayHarness;
  readonly hostKey: TestKey;
  readonly hostId: string;
  host: TestClient;
  readonly devices: Map<string, TestKey>;
  generation: number;
}

export async function startHost(harness: RelayHarness): Promise<HostSetup> {
  const hostKey = await makeKey();
  const hostId = hostKey.jkt; // self-certifying host id
  const host = await harness.mustConnect({ role: "host", hostId, key: hostKey });
  await host.sendControl({ t: "hold.sync" }); // what the daemon does after `hello`
  return { harness, hostKey, hostId, host, devices: new Map(), generation: 0 };
}

/** Host pushes a full registry mirror including a new device. */
export async function registerDevice(setup: HostSetup, deviceId: string, key?: TestKey): Promise<TestKey> {
  const deviceKey = key ?? (await makeKey());
  setup.devices.set(deviceId, deviceKey);
  await syncAllowlist(setup);
  return deviceKey;
}

export async function syncAllowlist(setup: HostSetup): Promise<void> {
  setup.generation += 1;
  await setup.host.sendControl({
    t: "allowlist.sync",
    generation: setup.generation,
    devices: [...setup.devices].map(([deviceId, key]) => ({ deviceId, jkt: key.jkt })),
  });
}

export async function connectDevice(setup: HostSetup, deviceId: string): Promise<TestClient> {
  const key = setup.devices.get(deviceId);
  if (!key) throw new Error(`unknown test device ${deviceId}`);
  return setup.harness.mustConnect({ role: "device", hostId: setup.hostId, key, deviceId });
}

/** Host reconnects and syncs (audit list + held-frame flush). `sync: false` stops after `hello`. */
export async function reconnectHost(setup: HostSetup, options: { sync?: boolean } = {}): Promise<TestClient> {
  setup.host = await setup.harness.mustConnect({
    role: "host",
    hostId: setup.hostId,
    key: setup.hostKey,
    allowlistGeneration: setup.generation,
  });
  if (options.sync !== false) await setup.host.sendControl({ t: "hold.sync" });
  return setup.host;
}

export interface BuiltFrame {
  readonly frame: ArrayBuffer;
  readonly commandId: string;
}

export function deviceFrame(
  setup: Pick<HostSetup, "hostId">,
  deviceId: string,
  options: { holdable?: boolean; frameType?: FrameType; commandId?: string; dedupeKey?: string; canary?: string; padding?: number } = {},
): BuiltFrame {
  const cid = options.commandId ?? commandId();
  const holdable = options.holdable ?? true;
  return {
    commandId: cid,
    frame: makeFrame(
      {
        hostId: setup.hostId,
        deviceId,
        frameType: options.frameType ?? (holdable ? "command" : "stream"),
        holdable,
        commandId: cid,
        ...(options.dedupeKey !== undefined ? { dedupeKey: options.dedupeKey } : {}),
      },
      fakeCiphertext(options.canary ?? "opaque", options.padding ?? 64),
    ),
  };
}
