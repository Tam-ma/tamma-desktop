/**
 * Composition root. Wires the cache store, route manager, sync client,
 * command client, offline queue engine, push wake handler and Live Activity
 * projector, and exposes the surface controllers. Screens only read
 * `AppModel.ui` and call controller methods — they never touch the wire.
 */

import { CommandClient, type CommandChannel, type DeviceIdentity } from "../commands/client";
import { createStore, type Store } from "../core/store";
import { createUuidV7, type RandomBytes } from "../core/uuidv7";
import { EMPTY_CACHE, type MobileCache, type RouteKind } from "../contracts/model";
import { PairingSession, type PairingDeps, type PairingStage } from "../pairing/session";
import { DEFAULT_NOTIFICATION_PREFS, type NotificationPrefs } from "../push/evaluate";
import { LiveActivityProjector, type LiveActivityBridge } from "../push/liveActivity";
import { WakeHandler, type LocalNotifier } from "../push/wake";
import { PromptQueueEngine, type QueueItem, type QueueSink } from "../queue/engine";
import type { DurableQueueStorage } from "../queue/storage";
import { InboxController, type CardLocalState } from "../surfaces/inbox";
import { OrcController } from "../surfaces/orc";
import type { HunkChannel } from "../surfaces/workflows";
import { SyncClient, type SyncChannel } from "../sync/syncClient";
import { RouteManager, switchToast, type ConnectionStatus, type RouteConnector } from "../transport/routeManager";
import type { VoicePrefs } from "../voice/voicePrompt";

export interface UiState {
  readonly connection: ConnectionStatus;
  readonly queue: readonly QueueItem[];
  readonly cardStates: ReadonlyMap<string, CardLocalState>;
  readonly pendingDial: number | null;
  readonly notifications: NotificationPrefs;
  readonly voice: VoicePrefs;
  readonly pairing: PairingStage;
  readonly toast: string | null;
  readonly bookmarks: ReadonlySet<string>;
}

export interface AppModelDeps {
  readonly identity: DeviceIdentity;
  readonly connectors: readonly RouteConnector[];
  /** Command/sync/hunk channels for the active route (sealed E2EE channel on device, demo host in demo mode). */
  readonly channels: (route: RouteKind) => { readonly commands: CommandChannel; readonly sync: SyncChannel; readonly hunks: HunkChannel };
  readonly storage: DurableQueueStorage;
  readonly notifier: LocalNotifier;
  readonly liveActivities: LiveActivityBridge | null;
  readonly now: () => number;
  readonly randomBytes: RandomBytes;
  readonly random?: () => number;
  readonly initialCache?: MobileCache;
  readonly tzOffsetMinutes?: number;
  /** Pairing crypto (hardware key generation + SHA-256); D7-1's native module on device. */
  readonly pairing: Omit<PairingDeps, "now">;
}

export class AppModel {
  readonly cache: Store<MobileCache>;
  readonly ui: Store<UiState>;
  readonly routes: RouteManager;
  readonly sync: SyncClient;
  readonly commands: CommandClient;
  readonly queue: PromptQueueEngine;
  readonly inbox: InboxController;
  readonly orc: OrcController;
  readonly wake: WakeHandler;
  readonly pairing: PairingSession;
  readonly tzOffsetMinutes: number;
  readonly #deps: AppModelDeps;
  readonly #projector = new LiveActivityProjector();

  private constructor(deps: AppModelDeps, queue: PromptQueueEngine, newId: () => string) {
    this.#deps = deps;
    this.tzOffsetMinutes = deps.tzOffsetMinutes ?? 0;
    this.cache = createStore(deps.initialCache ?? EMPTY_CACHE);
    this.queue = queue;
    this.ui = createStore<UiState>({
      connection: { status: "offline", since: deps.now(), generation: 0 },
      queue: queue.list(),
      cardStates: new Map(),
      pendingDial: null,
      notifications: DEFAULT_NOTIFICATION_PREFS,
      voice: { cloudDictationOptIn: false, locale: "en-US" },
      pairing: { stage: "idle" },
      toast: null,
      bookmarks: new Set(),
    });
    this.routes = new RouteManager({
      connectors: deps.connectors,
      now: deps.now,
      onStatus: (connection) => {
        this.ui.set((s) => ({ ...s, connection }));
        if (connection.status === "connected") void this.#onConnected();
      },
      onSwitch: (event) => {
        if (event.from !== null) this.ui.set((s) => ({ ...s, toast: switchToast(event) }));
      },
    });
    const channel = () => {
      const route = this.routes.activeRoute;
      return route ? deps.channels(route) : null;
    };
    this.sync = new SyncClient(this.cache, () => channel()?.sync ?? null, deps.now);
    this.commands = new CommandClient({
      identity: deps.identity,
      now: deps.now,
      newId,
      channel: {
        send: (envelope) => {
          const active = channel();
          return active ? active.commands.send(envelope) : Promise.resolve({ kind: "unreachable", reason: "offline" } as const);
        },
      },
    });
    queue.subscribe((items) => this.ui.set((s) => ({ ...s, queue: items })));
    this.inbox = new InboxController({
      cache: () => this.cache.get(),
      commands: this.commands,
      queue,
      isOnline: () => this.online,
      onLocalState: (id, state) => this.ui.set((s) => ({ ...s, cardStates: new Map(s.cardStates).set(id, state) })),
      tzOffsetMinutes: this.tzOffsetMinutes,
    });
    this.orc = new OrcController({ commands: this.commands, queue, drain: () => this.drainQueue() });
    this.pairing = new PairingSession({ ...deps.pairing, now: deps.now });
    this.pairing.subscribe((pairing) => this.ui.set((s) => ({ ...s, pairing })));
    this.wake = new WakeHandler({
      syncNow: () => this.sync.syncNow("wake"),
      cache: () => this.cache.get(),
      prefs: () => this.ui.get().notifications,
      notifier: deps.notifier,
      now: deps.now,
      tzOffsetMinutes: this.tzOffsetMinutes,
      afterSync: (cache) => void this.#projectLiveActivities(cache),
    });
  }

  static async create(deps: AppModelDeps): Promise<AppModel> {
    const newId = createUuidV7(deps.now, deps.randomBytes);
    const queue = await PromptQueueEngine.open({ storage: deps.storage, now: deps.now, newId, ...(deps.random ? { random: deps.random } : {}) });
    return new AppModel(deps, queue, newId);
  }

  get online(): boolean {
    return this.routes.activeRoute !== null;
  }

  get hunks(): HunkChannel | null {
    const route = this.routes.activeRoute;
    return route ? this.#deps.channels(route).hunks : null;
  }

  async start(): Promise<void> {
    await this.routes.connect("connected");
  }

  async syncNow(): Promise<void> {
    const result = await this.sync.syncNow("pull-to-refresh");
    if (result.ok) await this.#projectLiveActivities(this.cache.get());
  }

  drainQueue() {
    const sink: QueueSink = {
      route: () => this.routes.activeRoute,
      send: (item) => this.commands.send(this.commands.build(item.kind, item.payload, { commandId: item.commandId, expectedRevision: item.expectedRevision })),
    };
    return this.queue.drain(sink);
  }

  async setDial(value: number): Promise<void> {
    this.ui.set((s) => ({ ...s, pendingDial: value }));
    try {
      const result = await this.orc.setDial(value);
      const toast =
        result.kind === "unreachable"
          ? `Policy not changed — ${result.reason}`
          : result.kind === "receipt" && result.receipt.status === "rejected"
            ? result.receipt.reason
            : null;
      if (toast) this.ui.set((s) => ({ ...s, toast }));
      await this.sync.syncNow("reconnect");
    } finally {
      this.ui.set((s) => ({ ...s, pendingDial: null }));
    }
  }

  toggleBookmark(workflowId: string, turnId: string): void {
    const key = `${workflowId}/${turnId}`;
    this.ui.set((s) => {
      const next = new Set(s.bookmarks);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return { ...s, bookmarks: next };
    });
  }

  updateNotifications(patch: Partial<NotificationPrefs>): void {
    this.ui.set((s) => ({ ...s, notifications: { ...s.notifications, ...patch } }));
  }

  updateVoice(patch: Partial<VoicePrefs>): void {
    this.ui.set((s) => ({ ...s, voice: { ...s.voice, ...patch } }));
  }

  /** Settings pairing buttons → the pairing state machine. */
  async pairingAction(controlId: string): Promise<void> {
    try {
      if (controlId === "pairing:sas-match") this.pairing.confirmSas(true);
      else if (controlId === "pairing:sas-mismatch") this.pairing.confirmSas(false);
      else if (controlId === "pairing:cancel" || controlId === "pairing:restart") this.pairing.reset();
    } catch (error) {
      this.ui.set((s) => ({ ...s, toast: error instanceof Error ? error.message : "pairing error" }));
    }
  }

  /** A scanned QR payload: parse, then create keys + SAS. */
  async scanPairingCode(raw: string): Promise<void> {
    const stage = this.pairing.scan(raw);
    if (stage.stage !== "scanned") return;
    try {
      await this.pairing.prepareKeys();
    } catch (error) {
      this.pairing.reset();
      this.ui.set((s) => ({ ...s, toast: `Pairing stopped — ${error instanceof Error ? error.message : "device keys unavailable"}` }));
    }
  }

  dismissToast(): void {
    this.ui.set((s) => ({ ...s, toast: null }));
  }

  async #onConnected(): Promise<void> {
    await this.sync.syncNow("reconnect");
    await this.drainQueue();
    await this.sync.syncNow("reconnect");
    await this.#projectLiveActivities(this.cache.get());
  }

  async #projectLiveActivities(cache: MobileCache): Promise<void> {
    const bridge = this.#deps.liveActivities;
    if (!bridge) return;
    const ops = this.#projector.project(cache, this.#deps.now(), this.ui.get().notifications.liveActivities);
    if (ops.length > 0) await bridge.apply(ops);
  }
}
