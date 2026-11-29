/**
 * Demo composition: the full app wired to the in-process `DemoHost` over a
 * simulated LAN route, so the companion runs (and is reviewable) without a
 * paired workstation. Production composition swaps in the sealed E2EE
 * channel + real route connectors; every surface and controller is shared.
 */

import { HOUR_MS } from "../core/time";
import type { RandomBytes } from "../core/uuidv7";
import type { LocalNotifier } from "../push/wake";
import type { LiveActivityBridge } from "../push/liveActivity";
import { SerializedMemoryStorage } from "../queue/storage";
import type { DurableQueueStorage } from "../queue/storage";
import type { RouteConnector, RouteSession } from "../transport/routeManager";
import { AppModel, type AppModelDeps } from "./AppModel";
import { DemoHost } from "./demoHost";
import { DEMO_DEVICE_ID, DEMO_HOST_ID, demoProjections } from "./fixtures";

export interface DemoApp {
  readonly model: AppModel;
  readonly host: DemoHost;
  /** Simulate losing / regaining the workstation (offline queue demo). */
  setReachable(reachable: boolean): Promise<void>;
}

class DemoSession implements RouteSession {
  readonly kind = "lan" as const;
  #onClosed: ((reason: string) => void) | null = null;
  close(): void {}
  onClosed(callback: (reason: string) => void): void {
    this.#onClosed = callback;
  }
  drop(reason: string): void {
    this.#onClosed?.(reason);
  }
}

export async function createDemoApp(options: {
  readonly now?: () => number;
  readonly randomBytes: RandomBytes;
  readonly notifier: LocalNotifier;
  readonly liveActivities?: LiveActivityBridge | null;
  readonly storage?: DurableQueueStorage;
  readonly tzOffsetMinutes?: number;
  readonly pairing: AppModelDeps["pairing"];
}): Promise<DemoApp> {
  const now = options.now ?? (() => Date.now());
  const host = new DemoHost(demoProjections(now() - HOUR_MS / 60), now);
  let session: DemoSession | null = null;
  const lan: RouteConnector = {
    kind: "lan",
    async connect() {
      if (!host.online) throw new Error("workstation unreachable");
      session = new DemoSession();
      return session;
    },
  };
  const model = await AppModel.create({
    identity: { hostId: DEMO_HOST_ID, deviceId: DEMO_DEVICE_ID },
    connectors: [lan],
    channels: () => ({ commands: host, sync: host, hunks: host }),
    storage: options.storage ?? new SerializedMemoryStorage(),
    notifier: options.notifier,
    liveActivities: options.liveActivities ?? null,
    now,
    randomBytes: options.randomBytes,
    pairing: options.pairing,
    ...(options.tzOffsetMinutes !== undefined ? { tzOffsetMinutes: options.tzOffsetMinutes } : {}),
  });
  return {
    model,
    host,
    async setReachable(reachable) {
      host.online = reachable;
      if (!reachable) {
        session?.drop("workstation unreachable");
        await model.routes.idle();
      } else {
        await model.routes.connect("workstation reachable");
      }
    },
  };
}
