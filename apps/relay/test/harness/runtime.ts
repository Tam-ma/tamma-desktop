/**
 * Hermetic Cloudflare Durable Object runtime for tests.
 *
 * Hibernation is simulated *strictly*: `hibernate()` discards the
 * `HostRelayDO` instance entirely (all in-memory state), keeping only what the
 * real runtime keeps — SQLite storage, alarms, accepted sockets with their
 * tags and serialized attachments (≤ 2 KiB, structured-clone semantics). The
 * next event constructs a fresh instance. Auto-response pings are answered
 * without constructing an instance, like the real runtime.
 */

import { HostRelayDO, type HostRelayDeps } from "@tamma/saqr-relay/host-do";
import { handleRequest } from "@tamma/saqr-relay/worker";
import type { RelayLogEvent, RelayLogFields } from "@tamma/saqr-relay/logger";
import { DEFAULT_LIMITS, type RelayErrorCode, type RelayLimits } from "@tamma/saqr-protocol/protocol";
import type { PushTriggerChannel, WakePayload, WakeRoute } from "@tamma/saqr-relay/push";
import type {
  DurableObjectNamespaceLike,
  DurableObjectStateLike,
  DurableObjectStorageLike,
  RelayEnv,
  WebSocketLike,
} from "@tamma/saqr-relay/runtime";
import { FakeSqlStorage } from "./fake-sql.js";
import { makeDpopProof, type ProofOverrides, type TestKey } from "./keys.js";

const OPEN = 1;
const CLOSED = 3;
const MAX_ATTACHMENT_BYTES = 2048;

export type Message = string | ArrayBuffer;

function copyMessage(message: string | ArrayBuffer | ArrayBufferView): Message {
  if (typeof message === "string") return message;
  if (message instanceof ArrayBuffer) return message.slice(0);
  const view = new Uint8Array(message.buffer, message.byteOffset, message.byteLength);
  return view.slice().buffer;
}

export class FakeServerSocket implements WebSocketLike {
  readyState = OPEN;
  private attachment: unknown = null;

  constructor(readonly client: TestClient) {}

  send(message: string | ArrayBuffer | ArrayBufferView): void {
    if (this.readyState !== OPEN) throw new Error("WebSocket is not open");
    this.client.received.push(copyMessage(message));
  }

  close(code?: number, reason?: string): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    this.client.closed = { code: code ?? 1005, reason: reason ?? "" };
  }

  serializeAttachment(attachment: unknown): void {
    const size = new TextEncoder().encode(JSON.stringify(attachment)).byteLength;
    if (size > MAX_ATTACHMENT_BYTES) throw new Error("attachment exceeds 2 KiB");
    this.attachment = structuredClone(attachment);
  }

  deserializeAttachment(): unknown {
    return structuredClone(this.attachment);
  }
}

export class FakeDurableObjectState implements DurableObjectStateLike {
  readonly sql = new FakeSqlStorage();
  readonly storage: DurableObjectStorageLike;
  alarmAt: number | null = null;
  autoResponse: { request: string; response: string } | null = null;
  readonly sockets: { ws: FakeServerSocket; tags: string[] }[] = [];

  constructor() {
    const sql = this.sql;
    this.storage = {
      sql,
      transactionSync: (closure) => sql.transactionSync(closure),
      getAlarm: async () => this.alarmAt,
      setAlarm: async (time) => {
        this.alarmAt = time;
      },
      deleteAlarm: async () => {
        this.alarmAt = null;
      },
    };
  }

  acceptWebSocket(ws: WebSocketLike, tags: string[] = []): void {
    this.sockets.push({ ws: ws as FakeServerSocket, tags: [...tags] });
  }

  getWebSockets(tag?: string): WebSocketLike[] {
    return this.sockets
      .filter((s) => s.ws.readyState !== CLOSED && (tag === undefined || s.tags.includes(tag)))
      .map((s) => s.ws);
  }

  setWebSocketAutoResponse(pair?: unknown): void {
    this.autoResponse = (pair as { request: string; response: string } | undefined) ?? null;
  }
}

export class TestClient {
  readonly received: Message[] = [];
  closed: { code: number; reason: string } | null = null;
  server!: FakeServerSocket;

  constructor(
    private readonly harness: RelayHarness,
    readonly slot: HostSlot,
  ) {}

  async send(message: string | ArrayBuffer | Uint8Array): Promise<void> {
    const normalized: Message =
      typeof message === "string" || message instanceof ArrayBuffer ? message : message.slice().buffer;
    await this.harness.deliver(this, normalized);
  }

  async sendControl(message: Record<string, unknown>): Promise<void> {
    await this.send(JSON.stringify(message));
  }

  async close(code = 1000): Promise<void> {
    await this.harness.clientClose(this, code);
  }

  /** Simulate an abrupt network drop (no clean close handshake). */
  async drop(): Promise<void> {
    await this.harness.clientClose(this, 1006);
  }

  controls(type?: string): any[] {
    return this.received
      .filter((m): m is string => typeof m === "string" && m.startsWith("{"))
      .map((m) => JSON.parse(m) as { t: string })
      .filter((m) => type === undefined || m.t === type);
  }

  lastControl(type: string): any {
    const all = this.controls(type);
    return all[all.length - 1];
  }

  errors(): { code: RelayErrorCode; message: string; ref?: Record<string, unknown>; retryAfterMs?: number }[] {
    return this.controls("error");
  }

  frames(): ArrayBuffer[] {
    return this.received.filter((m): m is ArrayBuffer => m instanceof ArrayBuffer);
  }

  get open(): boolean {
    return this.server.readyState === OPEN;
  }

  clear(): void {
    this.received.length = 0;
  }
}

export interface HostSlot {
  readonly name: string;
  readonly state: FakeDurableObjectState;
  instance: HostRelayDO | null;
  starts: number;
  autoResponses: number;
}

export interface LogRecord {
  readonly event: RelayLogEvent;
  readonly fields: RelayLogFields | undefined;
}

export type ConnectResult =
  | { readonly ok: true; readonly status: 101; readonly client: TestClient }
  | { readonly ok: false; readonly status: number; readonly code: RelayErrorCode; readonly body: unknown };

export interface ConnectOptions {
  readonly role: "host" | "device" | "pairing";
  readonly hostId: string;
  readonly key: TestKey;
  readonly deviceId?: string;
  readonly pairingHandle?: string;
  readonly allowlistGeneration?: number;
  /** `null` = send no DPoP header; a string = send it verbatim. */
  readonly proof?: string | null;
  readonly proofOverrides?: ProofOverrides;
  readonly extraHeaders?: Record<string, string>;
  readonly method?: string;
  readonly upgrade?: boolean;
}

export interface HarnessOptions {
  readonly limits?: Partial<RelayLimits>;
  readonly startTime?: number;
  readonly origin?: string;
}

export class RelayHarness {
  now: number;
  readonly origin: string;
  readonly logs: LogRecord[] = [];
  readonly wakes: { route: WakeRoute; payload: WakePayload; raw: string }[] = [];
  readonly slots = new Map<string, HostSlot>();
  readonly env: RelayEnv;
  readonly limits: RelayLimits;
  failNextWake = false;

  constructor(options: HarnessOptions = {}) {
    this.now = options.startTime ?? Date.UTC(2026, 10, 28, 12, 0, 0);
    this.origin = options.origin ?? "https://relay.example.test";
    this.limits = { ...DEFAULT_LIMITS, ...options.limits };
    const namespace: DurableObjectNamespaceLike = {
      idFromName: (name) => ({ name, toString: () => `do:${name}` }) as { name: string; toString(): string },
      get: (id) => ({
        fetch: (request) => this.instanceFor(this.slot((id as { name: string }).name)).fetch(request),
      }),
    };
    this.env = { HOST_RELAY: namespace };
  }

  // -- slots & instances ------------------------------------------------------

  slot(name: string): HostSlot {
    let slot = this.slots.get(name);
    if (!slot) {
      slot = { name, state: new FakeDurableObjectState(), instance: null, starts: 0, autoResponses: 0 };
      this.slots.set(name, slot);
    }
    return slot;
  }

  private pushChannel(): PushTriggerChannel {
    return {
      trigger: async (route, payload) => {
        if (this.failNextWake) {
          this.failNextWake = false;
          throw new Error("push gateway unavailable");
        }
        this.wakes.push({ route, payload, raw: JSON.stringify(payload) });
      },
    };
  }

  depsFor(slot: HostSlot): Partial<HostRelayDeps> {
    return {
      now: () => this.now,
      limits: this.limits,
      logger: { log: (event, fields) => this.logs.push({ event, fields }) },
      pushTrigger: this.pushChannel(),
      autoResponsePair: () => ({ request: "ping", response: "pong" }),
      upgrade: () => {
        const client = new TestClient(this, slot);
        const server = new FakeServerSocket(client);
        client.server = server;
        return {
          server,
          response: () => ({ status: 101, webSocket: client, headers: new Headers() }) as unknown as Response,
        };
      },
    };
  }

  instanceFor(slot: HostSlot): HostRelayDO {
    if (!slot.instance) {
      slot.instance = new HostRelayDO(slot.state, this.env, this.depsFor(slot));
      slot.starts += 1;
    }
    return slot.instance;
  }

  /** Evict DO instances (all, or one host's): only storage + sockets survive. */
  hibernate(hostId?: string): void {
    for (const slot of this.slots.values()) if (hostId === undefined || slot.name === hostId) slot.instance = null;
  }

  isAwake(hostId: string): boolean {
    return this.slot(hostId).instance !== null;
  }

  // -- events -----------------------------------------------------------------

  async deliver(client: TestClient, message: Message): Promise<void> {
    if (client.server.readyState !== OPEN) throw new Error("client socket is closed");
    const slot = client.slot;
    const auto = slot.state.autoResponse;
    if (typeof message === "string" && auto && message === auto.request) {
      client.received.push(auto.response);
      slot.autoResponses += 1;
      return;
    }
    await this.instanceFor(slot).webSocketMessage(client.server, message);
  }

  async clientClose(client: TestClient, code: number): Promise<void> {
    if (client.server.readyState === CLOSED) return;
    client.server.readyState = CLOSED;
    client.closed = { code, reason: "client" };
    await this.instanceFor(client.slot).webSocketClose(client.server, code, "", code !== 1006);
  }

  /** Advance the clock, firing due alarms (like the runtime would). */
  async advance(ms: number): Promise<void> {
    const target = this.now + ms;
    for (let guard = 0; guard < 10_000; guard += 1) {
      let next: HostSlot | null = null;
      for (const slot of this.slots.values()) {
        const at = slot.state.alarmAt;
        if (at !== null && at <= target && (next === null || at < (next.state.alarmAt ?? Infinity))) next = slot;
      }
      if (!next) break;
      this.now = Math.max(this.now, next.state.alarmAt ?? this.now);
      next.state.alarmAt = null;
      await this.instanceFor(next).alarm();
    }
    this.now = target;
  }

  // -- ingress ----------------------------------------------------------------

  connectUrl(options: Pick<ConnectOptions, "role" | "hostId" | "deviceId" | "pairingHandle">): string {
    const url = new URL(`${this.origin}/v1/hosts/${options.hostId}/connect`);
    url.searchParams.set("role", options.role);
    if (options.deviceId) url.searchParams.set("deviceId", options.deviceId);
    if (options.pairingHandle) url.searchParams.set("pairingHandle", options.pairingHandle);
    return url.toString();
  }

  async connect(options: ConnectOptions): Promise<ConnectResult> {
    const url = this.connectUrl(options);
    const method = options.method ?? "GET";
    const headers: Record<string, string> = { ...options.extraHeaders };
    if (options.upgrade !== false) headers["upgrade"] = "websocket";
    const proof =
      options.proof !== undefined
        ? options.proof
        : await makeDpopProof(options.key, method, url, this.now, options.proofOverrides);
    if (proof !== null) headers["dpop"] = proof;
    if (options.allowlistGeneration !== undefined) {
      headers["x-tamma-allowlist-generation"] = String(options.allowlistGeneration);
    }
    const response = await handleRequest(new Request(url, { method, headers }), this.env, { now: this.now });
    if (response.status === 101) {
      return { ok: true, status: 101, client: (response as unknown as { webSocket: TestClient }).webSocket };
    }
    const body = (await response.json()) as { error: { code: RelayErrorCode } };
    return { ok: false, status: response.status, code: body.error.code, body };
  }

  async mustConnect(options: ConnectOptions): Promise<TestClient> {
    const result = await this.connect(options);
    if (!result.ok) throw new Error(`connect refused: ${result.status} ${result.code}`);
    return result.client;
  }

  // -- inspection -------------------------------------------------------------

  counters(hostId: string): Record<string, number> {
    const row = this.slot(hostId)
      .state.sql.db.prepare("SELECT v FROM meta WHERE k = 'counters'")
      .get() as { v: string } | undefined;
    return row ? (JSON.parse(row.v) as Record<string, number>) : {};
  }

  dumpState(hostId: string, includeBodies = false): Record<string, Record<string, unknown>[]> {
    return this.slot(hostId).state.sql.dump({ includeBodies });
  }

  /** Aggregate row stats (cheap enough to check on every soak step). */
  rowStats(hostId: string): { total: number; held: number; maxHeldPerDevice: number } {
    const db = this.slot(hostId).state.sql.db;
    const totals = db
      .prepare("SELECT COUNT(*) AS total, COALESCE(SUM(state = 'held'), 0) AS held FROM held_frames")
      .get() as { total: number; held: number };
    const perDevice = db
      .prepare("SELECT COALESCE(MAX(c), 0) AS m FROM (SELECT COUNT(*) AS c FROM held_frames WHERE state = 'held' GROUP BY device_id)")
      .get() as { m: number };
    return { total: Number(totals.total), held: Number(totals.held), maxHeldPerDevice: Number(perDevice.m) };
  }

  heldRows(hostId: string): { state: string; device_id: string; dedupe_key: string; has_body: number }[] {
    return this.slot(hostId)
      .state.sql.db.prepare(
        "SELECT state, device_id, dedupe_key, body IS NOT NULL AS has_body FROM held_frames ORDER BY seq",
      )
      .all() as { state: string; device_id: string; dedupe_key: string; has_body: number }[];
  }
}
