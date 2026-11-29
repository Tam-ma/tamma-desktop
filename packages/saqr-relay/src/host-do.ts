/**
 * `HostRelayDO` — one Durable Object per host: the host's mailbox, not a broker.
 *
 * - **Isolation:** the Worker routes by `idFromName(hostId)`; the DO binds
 *   itself to the first `hostId` it serves and refuses any other (AC1).
 * - **Hibernation:** sockets are accepted with `ctx.acceptWebSocket` and all
 *   routing state lives in socket attachments + SQLite. Nothing required for
 *   correctness lives only in memory, so a hibernate/wake cycle is as boring
 *   as a constructor call (AC4). `ping` is answered by the runtime's
 *   auto-response without waking the object.
 * - **Opacity:** binary frames are forwarded/held as the original bytes; only
 *   the routing header is read (`envelope.ts`). No code path can read
 *   ciphertext (AC2, enforced by `scripts/opacity-gate.ts`).
 * - **Holding:** holdable device→host frames go through a per-device FIFO in
 *   SQLite with a 24 h TTL and `(deviceId, dedupeKey)` dedupe. Frames stay
 *   `held` until the host acks them, so a lost connection or lost ack means
 *   redelivery (the daemon's `command_receipts` makes execution at-most-once)
 *   and a phone retry collapses to the existing row (AC5–AC7).
 */

import { decodeEnvelopeHeader, dedupeKeyOf, type FrameHeader } from "@tamma/saqr-protocol/envelope";
import { errorResponse } from "./http.js";
import { consoleLogger, type RelayLogger } from "./logger.js";
import { BucketRegistry } from "./rate-limit.js";
import {
  AUTO_RESPONSE,
  CLOSE_CODES,
  DEDUPE_KEY_PATTERN,
  DEFAULT_LIMITS,
  DEVICE_ID_PATTERN,
  HOLD_TTL_MS,
  JKT_PATTERN,
  MAX_CONTROL_BYTES,
  MAX_FRAME_BYTES,
  PAIRING_HANDLE_PATTERN,
  PROTOCOL_VERSION,
  RELAY_ERROR_MESSAGES,
  WAKE_CODE_PATTERN,
  type BucketSpec,
  type FrameRef,
  type RelayControl,
  type RelayErrorCode,
  type RelayLimits,
  type Role,
} from "@tamma/saqr-protocol/protocol";
import {
  buildWakePayload,
  httpPushTrigger,
  isValidEndpointRef,
  noopPushTrigger,
  type PushTriggerChannel,
} from "./push.js";
import type { DurableObjectStateLike, RelayEnv, WebSocketLike } from "./runtime.js";
import { WS_OPEN } from "./runtime.js";
import { RelayStore, toHoldStateItem, type HeldRow } from "./storage.js";

/** Headers the ingress Worker sets after authenticating; stripped from client input. */
export const INTERNAL_HEADERS = Object.freeze({
  hostId: "x-tamma-relay-host-id",
  role: "x-tamma-relay-role",
  jkt: "x-tamma-relay-jkt",
  jti: "x-tamma-relay-jti",
  deviceId: "x-tamma-relay-device-id",
  pairingHandle: "x-tamma-relay-pairing-handle",
  allowlistGeneration: "x-tamma-relay-allowlist-generation",
});

export interface UpgradeHandle {
  readonly server: WebSocketLike;
  response(): Response;
}

export interface HostRelayDeps {
  readonly now: () => number;
  readonly logger: RelayLogger;
  readonly pushTrigger: PushTriggerChannel;
  readonly limits: RelayLimits;
  readonly upgrade: () => UpgradeHandle;
  readonly autoResponsePair: (() => unknown) | null;
}

interface SocketAttachment {
  readonly r: Role;
  /** device id (device role) or provisional device key thumbprint (pairing role) */
  readonly d?: string;
  /** pairing handle (pairing role) */
  readonly p?: string;
  /** host session generation */
  readonly g: number;
  readonly c: number;
  /** host only: 1 once the host sent `hold.sync` (held frames flushed, live holding forwards allowed) */
  readonly s?: number;
}

type WsGlobals = {
  WebSocketPair?: new () => { 0: WebSocketLike; 1: WebSocketLike };
  WebSocketRequestResponsePair?: new (request: string, response: string) => unknown;
};

function workersUpgrade(): UpgradeHandle {
  const Pair = (globalThis as WsGlobals).WebSocketPair;
  if (!Pair) throw new Error("WebSocketPair is not available in this runtime");
  const pair = new Pair();
  const client = pair[0];
  const server = pair[1];
  return {
    server,
    response: () => new Response(null, { status: 101, webSocket: client } as ResponseInit),
  };
}

function workersAutoResponsePair(): unknown {
  const Pair = (globalThis as WsGlobals).WebSocketRequestResponsePair;
  return Pair ? new Pair(AUTO_RESPONSE.request, AUTO_RESPONSE.response) : null;
}

export function defaultDeps(env: RelayEnv): HostRelayDeps {
  return {
    now: () => Date.now(),
    logger: consoleLogger,
    pushTrigger: env.PUSH_GATEWAY_URL ? httpPushTrigger(env.PUSH_GATEWAY_URL, env.PUSH_GATEWAY_TOKEN) : noopPushTrigger,
    limits: DEFAULT_LIMITS,
    upgrade: workersUpgrade,
    autoResponsePair: workersAutoResponsePair,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readAttachment(ws: WebSocketLike): SocketAttachment | null {
  let value: unknown;
  try {
    value = ws.deserializeAttachment();
  } catch {
    return null;
  }
  if (!isRecord(value)) return null;
  const r = value["r"];
  if (r !== "host" && r !== "device" && r !== "pairing") return null;
  const d = typeof value["d"] === "string" ? value["d"] : undefined;
  const p = typeof value["p"] === "string" ? value["p"] : undefined;
  return {
    r,
    ...(d !== undefined ? { d } : {}),
    ...(p !== undefined ? { p } : {}),
    g: typeof value["g"] === "number" ? value["g"] : 0,
    c: typeof value["c"] === "number" ? value["c"] : 0,
    ...(value["s"] === 1 ? { s: 1 } : {}),
  };
}

function refOf(header: FrameHeader): FrameRef {
  return {
    frameType: header.frameType,
    ...(header.commandId !== undefined ? { commandId: header.commandId } : {}),
    ...(header.dedupeKey !== undefined ? { dedupeKey: header.dedupeKey } : {}),
  };
}

function isStringArray(value: unknown, max: number, pattern: RegExp): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= max &&
    value.every((v) => typeof v === "string" && pattern.test(v))
  );
}

function isNonNegativeInt(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

const SWEEP_INTERVAL_MS = 1000;
const PRUNE_ALARM_INTERVAL_MS = 60 * 60 * 1000;
const MAX_AUDIT_BATCHES = 50;
const AUDIT_BATCH = 100;
const FLUSH_PAGE = 32;

export class HostRelayDO {
  private readonly deps: HostRelayDeps;
  private readonly store: RelayStore;
  private readonly buckets = new BucketRegistry(256);
  private readonly counters: Record<string, number>;
  private countersDirty = false;
  private boundHostId: string | null = null;
  private lastSweepAt: number | null = null;
  /** False until a host has bound this object: unauthenticated probes must not create storage. */
  private schemaReady: boolean;

  constructor(
    private readonly ctx: DurableObjectStateLike,
    env: RelayEnv,
    deps: Partial<HostRelayDeps> = {},
  ) {
    this.deps = { ...defaultDeps(env), ...deps };
    this.store = new RelayStore(ctx.storage.sql);
    this.schemaReady = this.store.schemaExists();
    if (this.schemaReady) this.store.migrate(); // additive, idempotent
    this.counters = this.schemaReady ? this.store.loadCounters() : {};
    const pair = this.deps.autoResponsePair?.();
    if (pair) ctx.setWebSocketAutoResponse(pair);
    // Counts constructor runs: first start + every wake from hibernation.
    this.bump("do_starts");
    this.flushCounters();
    this.deps.logger.log("do.start");
  }

  // ---------------------------------------------------------------------------
  // Runtime entry points
  // ---------------------------------------------------------------------------

  async fetch(request: Request): Promise<Response> {
    return this.run(async () => {
      const now = this.deps.now();
      const headers = request.headers;
      const hostId = headers.get(INTERNAL_HEADERS.hostId);
      const role = headers.get(INTERNAL_HEADERS.role);
      const jkt = headers.get(INTERNAL_HEADERS.jkt);
      const jti = headers.get(INTERNAL_HEADERS.jti);
      if (!hostId || !role || !jkt || !jti) return this.refuse("BAD_REQUEST");

      // Only the host (self-certified: jkt === hostId, checked by the Worker and
      // again below) may create this object's storage. Device/pairing probes for
      // a host that never connected are refused without writing anything.
      if (!this.schemaReady) {
        if (role !== "host" || jkt !== hostId) return this.refuse("DEVICE_UNKNOWN");
        this.store.migrate();
        this.schemaReady = true;
      }
      const bound = this.hostId();
      if (bound === null) {
        if (role !== "host" || jkt !== hostId) return this.refuse("DEVICE_UNKNOWN");
        this.store.setMeta("host_id", hostId);
        this.boundHostId = hostId;
      } else if (bound !== hostId) {
        return this.refuse("HOST_MISMATCH");
      }

      switch (role) {
        case "host":
          return this.acceptHost(now, jkt, jti, headers);
        case "device":
          return this.acceptDevice(now, jkt, jti, headers);
        case "pairing":
          return this.acceptPairing(now, jkt, jti, headers);
        default:
          return this.refuse("BAD_REQUEST");
      }
    });
  }

  async webSocketMessage(ws: WebSocketLike, message: string | ArrayBuffer): Promise<void> {
    await this.run(async () => {
      const now = this.deps.now();
      const attachment = readAttachment(ws);
      if (!attachment) {
        this.safeClose(ws, CLOSE_CODES.INTERNAL, "INTERNAL");
        return;
      }
      await this.sweep(now, false);
      if (ws.readyState !== WS_OPEN) return; // the sweep may have just closed this socket
      if (typeof message === "string") await this.onControl(ws, attachment, message, now);
      else await this.onFrame(ws, attachment, message, now);
    });
  }

  async webSocketClose(ws: WebSocketLike, code: number, _reason: string, _wasClean: boolean): Promise<void> {
    await this.run(async () => {
      const attachment = readAttachment(ws);
      this.bump("sockets_closed");
      // Rate buckets are deliberately kept across reconnects (bounded registry).
      this.deps.logger.log("socket.closed", {
        ...(attachment ? { role: attachment.r } : {}),
        closeCode: code,
      });
      this.safeClose(ws, CLOSE_CODES.NORMAL, "closed");
    });
  }

  async webSocketError(ws: WebSocketLike, _error: unknown): Promise<void> {
    await this.run(async () => {
      this.bump("socket_errors");
      this.deps.logger.log("socket.error");
      this.safeClose(ws, CLOSE_CODES.INTERNAL, "INTERNAL");
    });
  }

  async alarm(): Promise<void> {
    await this.run(async () => {
      const now = this.deps.now();
      await this.sweep(now, true);
      await this.scheduleAlarm(now, true);
    });
  }

  // ---------------------------------------------------------------------------
  // Ingress (after the Worker verified the DPoP proof signature)
  // ---------------------------------------------------------------------------

  private async acceptHost(now: number, jkt: string, jti: string, headers: Headers): Promise<Response> {
    // Self-certifying host identity: hostId is the host key's JWK thumbprint.
    if (jkt !== this.hostId()) return this.refuse("HOST_KEY_MISMATCH");
    if (!this.recordJti(jkt, jti, now)) return this.refuse("DPOP_REPLAYED");
    await this.sweep(now, true);

    for (const previous of this.openSockets("host")) {
      this.safeClose(previous, CLOSE_CODES.SUPERSEDED, "superseded");
    }
    const generation = Number(this.store.getMeta("host_generation") ?? "0") + 1;
    this.store.setMeta("host_generation", String(generation));

    // Fail closed when the host's registry generation differs from the mirror.
    const claimed = headers.get(INTERNAL_HEADERS.allowlistGeneration);
    const mirrored = this.store.getMeta("allowlist_generation");
    if (claimed !== null && mirrored !== null && claimed !== mirrored) {
      this.store.setMeta("allowlist_stale", "1");
      for (const socket of this.openSockets("device")) {
        this.safeClose(socket, CLOSE_CODES.ALLOWLIST_STALE, "ALLOWLIST_STALE");
      }
    }

    const { server, response } = this.deps.upgrade();
    this.ctx.acceptWebSocket(server, ["host"]);
    server.serializeAttachment({ r: "host", g: generation, c: now } satisfies SocketAttachment);
    this.bump("connections_host");
    this.deps.logger.log("socket.accepted", { role: "host" });

    // Best-effort greeting only. The audit + held-frame flush wait for the host's
    // `hold.sync`, i.e. until the socket is certainly established, so delivery
    // never depends on sends made before the 101 response is returned.
    this.send(server, { t: "hello", v: PROTOCOL_VERSION, role: "host", hostOnline: true, generation });
    return response();
  }

  private async acceptDevice(now: number, jkt: string, jti: string, headers: Headers): Promise<Response> {
    const deviceId = headers.get(INTERNAL_HEADERS.deviceId);
    if (!deviceId || !DEVICE_ID_PATTERN.test(deviceId)) return this.refuse("BAD_REQUEST");
    const entry = this.store.getDevice(deviceId);
    if (!entry) return this.refuse(this.store.isRevoked(deviceId) ? "HOST_REVOKED" : "DEVICE_UNKNOWN");
    if (entry.jkt !== jkt) return this.refuse("DEVICE_UNKNOWN");
    if (this.store.getMeta("allowlist_stale") === "1") return this.refuse("ALLOWLIST_STALE");
    const limits = this.deps.limits;
    if (
      this.openSockets("device").length >= limits.maxDeviceSockets ||
      this.openSockets(`device:${deviceId}`).length >= limits.maxSocketsPerDevice
    ) {
      return this.refuse("CONNECTION_LIMIT");
    }
    // Reconnect churn is budgeted, and buckets survive reconnects, so a device
    // cannot reset its frame/holdable budgets by reconnecting.
    if (!this.buckets.takeAll([{ key: `c:${deviceId}`, spec: limits.rate.deviceConnects, amount: 1 }], now).ok) {
      return this.refuse("RATE_LIMITED");
    }
    if (!this.recordJti(jkt, jti, now)) return this.refuse("DPOP_REPLAYED");
    await this.sweep(now, true);

    const { server, response } = this.deps.upgrade();
    this.ctx.acceptWebSocket(server, ["device", `device:${deviceId}`]);
    server.serializeAttachment({ r: "device", d: deviceId, g: 0, c: now } satisfies SocketAttachment);
    this.bump("connections_device");
    this.deps.logger.log("socket.accepted", { role: "device" });

    this.send(server, { t: "hello", v: PROTOCOL_VERSION, role: "device", hostOnline: this.hostSocket() !== null });
    const unacked = this.store.listUnackedReceipts(deviceId, limits.holdQueryPageSize);
    if (unacked.length > 0) {
      this.send(server, { t: "hold.states", items: unacked.map(toHoldStateItem), unknown: [], nextCursor: null });
    }
    return response();
  }

  private async acceptPairing(now: number, jkt: string, jti: string, headers: Headers): Promise<Response> {
    const handle = headers.get(INTERNAL_HEADERS.pairingHandle);
    if (!handle || !PAIRING_HANDLE_PATTERN.test(handle)) return this.refuse("BAD_REQUEST");
    const intent = this.store.getPairingIntent(handle);
    if (
      !intent ||
      intent.consumedAt !== null ||
      intent.expiresAt <= now ||
      intent.attempts >= this.deps.limits.maxPairingAttemptsPerIntent
    ) {
      return this.refuse("PAIRING_UNAVAILABLE");
    }
    if (this.hostSocket() === null) return this.refuse("HOST_OFFLINE");
    if (!this.recordJti(jkt, jti, now)) return this.refuse("DPOP_REPLAYED");
    this.store.bumpPairingAttempts(handle);
    await this.sweep(now, true);

    const { server, response } = this.deps.upgrade();
    this.ctx.acceptWebSocket(server, ["pairing", `pairing:${handle}`]);
    // A provisional device is identified by its DPoP key thumbprint.
    server.serializeAttachment({ r: "pairing", d: jkt, p: handle, g: 0, c: now } satisfies SocketAttachment);
    this.bump("connections_pairing");
    this.deps.logger.log("socket.accepted", { role: "pairing" });
    this.send(server, { t: "hello", v: PROTOCOL_VERSION, role: "pairing", hostOnline: true });
    return response();
  }

  // ---------------------------------------------------------------------------
  // Opaque frames
  // ---------------------------------------------------------------------------

  private async onFrame(ws: WebSocketLike, attachment: SocketAttachment, frame: ArrayBuffer, now: number) {
    const bytes = frame.byteLength;
    this.bump("frames_in");
    this.bump("bytes_in", bytes);
    if (bytes > MAX_FRAME_BYTES) {
      this.bump("frames_too_large");
      this.sendError(ws, "FRAME_TOO_LARGE");
      return;
    }
    const rate = this.rateCheck(attachment, bytes, now);
    if (!rate.ok) {
      this.bump("frames_rate_limited");
      this.sendError(ws, "RATE_LIMITED", undefined, rate.retryAfterMs);
      return;
    }
    const decoded = decodeEnvelopeHeader(frame);
    if (!decoded.ok) {
      this.bump("frames_malformed");
      this.sendError(ws, decoded.code);
      return;
    }
    const header = decoded.header;
    const ref = refOf(header);
    if (header.hostId !== this.hostId()) {
      this.sendError(ws, "ROUTING_MISMATCH", ref);
      return;
    }
    switch (attachment.r) {
      case "device":
        await this.frameFromDevice(ws, attachment, frame, header, ref, now);
        return;
      case "host":
        this.frameFromHost(ws, frame, header, ref);
        return;
      case "pairing":
        this.frameFromPairing(ws, attachment, frame, header, ref);
        return;
    }
  }

  private async frameFromDevice(
    ws: WebSocketLike,
    attachment: SocketAttachment,
    frame: ArrayBuffer,
    header: FrameHeader,
    ref: FrameRef,
    now: number,
  ) {
    if (header.deviceId !== attachment.d) {
      this.sendError(ws, "ROUTING_MISMATCH", ref);
      return;
    }
    if (header.frameType === "pairing") {
      this.sendError(ws, "FRAME_TYPE_NOT_ALLOWED", ref);
      return;
    }
    if (header.holdable) {
      await this.hold(ws, header.deviceId, frame, header, ref, now);
      return;
    }
    const host = this.hostSocket();
    if (!host) {
      this.bump("frames_refused");
      this.sendError(ws, "HOST_OFFLINE", ref);
      return;
    }
    this.forward(host, frame, header);
  }

  private frameFromHost(ws: WebSocketLike, frame: ArrayBuffer, header: FrameHeader, ref: FrameRef) {
    if (header.holdable) {
      this.sendError(ws, "NOT_HOLDABLE", { ...ref, deviceId: header.deviceId });
      return;
    }
    const targets =
      header.frameType === "pairing"
        ? this.openSockets("pairing").filter((s) => readAttachment(s)?.d === header.deviceId)
        : this.openSockets(`device:${header.deviceId}`);
    if (targets.length === 0) {
      this.bump("frames_refused");
      this.sendError(ws, "DEVICE_OFFLINE", { ...ref, deviceId: header.deviceId });
      return;
    }
    for (const target of targets) this.forward(target, frame, header);
  }

  private frameFromPairing(
    ws: WebSocketLike,
    attachment: SocketAttachment,
    frame: ArrayBuffer,
    header: FrameHeader,
    ref: FrameRef,
  ) {
    if (header.frameType !== "pairing") {
      this.sendError(ws, "FRAME_TYPE_NOT_ALLOWED", ref);
      return;
    }
    if (header.deviceId !== attachment.d) {
      this.sendError(ws, "ROUTING_MISMATCH", ref);
      return;
    }
    // The intent must still be live: a provisional socket never outlives it.
    if (!this.pairingIntentLive(attachment.p, this.deps.now())) {
      this.sendError(ws, "PAIRING_UNAVAILABLE", ref);
      this.safeClose(ws, CLOSE_CODES.PAIRING_CLOSED, "PAIRING_UNAVAILABLE");
      return;
    }
    const host = this.hostSocket();
    if (!host) {
      this.bump("frames_refused");
      this.sendError(ws, "HOST_OFFLINE", ref);
      return;
    }
    this.forward(host, frame, header);
  }

  private pairingIntentLive(handle: string | undefined, now: number): boolean {
    if (!handle) return false;
    const intent = this.store.getPairingIntent(handle);
    return intent !== null && intent.consumedAt === null && intent.expiresAt > now;
  }

  /** Pass the original bytes through unchanged. */
  private forward(target: WebSocketLike, frame: ArrayBuffer, header: FrameHeader): boolean {
    if (!this.sendBinary(target, frame)) return false;
    this.bump("frames_forwarded");
    this.bump("frames_out");
    this.bump("bytes_out", frame.byteLength);
    this.deps.logger.log("frame.forwarded", { frameType: header.frameType, bytes: frame.byteLength });
    return true;
  }

  private sendBinary(target: WebSocketLike, frame: ArrayBuffer): boolean {
    try {
      target.send(frame);
      return true;
    } catch {
      this.bump("send_failures");
      return false;
    }
  }

  private async hold(
    ws: WebSocketLike,
    deviceId: string,
    frame: ArrayBuffer,
    header: FrameHeader,
    ref: FrameRef,
    now: number,
  ) {
    const limits = this.deps.limits;
    const dedupeKey = dedupeKeyOf(header);
    if (dedupeKey === null) {
      this.sendError(ws, "MALFORMED_FRAME", ref);
      return;
    }
    const holdBucket = this.buckets.takeAll(
      [{ key: `d:${deviceId}:h`, spec: limits.rate.deviceHoldable, amount: 1 }],
      now,
    );
    if (!holdBucket.ok) {
      this.bump("frames_rate_limited");
      this.sendError(ws, "RATE_LIMITED", ref, holdBucket.retryAfterMs);
      return;
    }

    // DO-layer dedupe: a retry of the same command collapses to the existing row.
    const existing = this.store.findByKey(deviceId, dedupeKey);
    if (existing) {
      if (existing.state === "refused" && existing.reason === "QUEUE_FULL") {
        this.store.deleteRow(existing.seq); // a refused frame may be retried once there is room
      } else {
        this.bump("duplicates_collapsed");
        this.deps.logger.log("frame.duplicate", { frameType: header.frameType });
        this.sendReceipt(ws, existing, true, false);
        return;
      }
    }

    const bytes = frame.byteLength;
    const { host: hostTotals, device: deviceTotals } = this.store.heldTotalsFor(deviceId);
    if (
      hostTotals.frames + 1 > limits.maxHeldFramesPerHost ||
      deviceTotals.frames + 1 > limits.maxHeldFramesPerDevice ||
      hostTotals.bytes + bytes > limits.maxHeldBytesPerHost ||
      deviceTotals.bytes + bytes > limits.maxHeldBytesPerDevice
    ) {
      const refused = this.store.insertRefused({
        deviceId,
        dedupeKey,
        commandId: header.commandId ?? null,
        frameType: header.frameType,
        byteLength: bytes,
        arrivedAt: now,
        reason: "QUEUE_FULL",
      });
      this.bump("frames_refused");
      this.deps.logger.log("frame.refused", { code: "QUEUE_FULL", depth: hostTotals.frames });
      this.sendError(ws, "QUEUE_FULL", ref);
      this.sendReceipt(ws, refused, false, false);
      // Tombstones are capped by the (throttled) sweep; overshoot between sweeps
      // is bounded by the holdable rate limit, so no per-frame prune is needed.
      return;
    }

    const row = this.store.insertHeld({
      deviceId,
      dedupeKey,
      commandId: header.commandId ?? null,
      frameType: header.frameType,
      arrivedAt: now,
      expiresAt: now + HOLD_TTL_MS,
      frame,
    });
    this.bump("frames_held");
    this.bump("bytes_held", bytes);
    this.deps.logger.log("frame.held", { frameType: header.frameType, bytes, depth: hostTotals.frames + 1 });

    // Forward live only to a host that has synced: before `hold.sync` the older
    // held frames have not been flushed yet, and per-device FIFO must hold.
    const host = this.syncedHostSocket();
    let forwarded = false;
    if (host && this.sendBinary(host, frame)) {
      // Still recorded as held until the host acks: a lost ack means redelivery.
      this.store.markSent(row.seq);
      this.bump("frames_out");
      this.bump("bytes_out", bytes);
      forwarded = true;
    }
    this.sendReceipt(ws, { ...row, deliveryAttempts: forwarded ? 1 : 0 }, false, forwarded);
    await this.scheduleAlarm(now, false);
    if (!this.hostSocket()) await this.maybeWake(now);
  }

  /** Flush held frames in seq order, page by page (bounded memory), stopping on a send failure. */
  private flushHeldTo(host: WebSocketLike) {
    const total = this.store.heldTotals().frames;
    this.send(host, { t: "hold.flush", count: total, oldestArrivedAt: this.store.oldestHeldArrival() });
    let after = 0;
    let sent = 0;
    for (;;) {
      const page = this.store.listHeldForDelivery(after, FLUSH_PAGE);
      if (page.length === 0) break;
      for (const frame of page) {
        if (!this.sendBinary(host, frame.opaqueFrame)) {
          if (sent > 0) this.deps.logger.log("hold.flushed", { count: sent });
          return;
        }
        this.store.markSent(frame.seq);
        this.bump("frames_out");
        this.bump("bytes_out", frame.opaqueFrame.byteLength);
        this.bump("frames_redelivered");
        sent += 1;
        after = frame.seq;
      }
    }
    if (sent > 0) this.deps.logger.log("hold.flushed", { count: sent });
  }

  // ---------------------------------------------------------------------------
  // Control messages
  // ---------------------------------------------------------------------------

  private async onControl(ws: WebSocketLike, attachment: SocketAttachment, text: string, now: number) {
    this.bump("controls_in");
    if (text.length > MAX_CONTROL_BYTES) {
      this.sendError(ws, "CONTROL_TOO_LARGE");
      return;
    }
    const rate = this.rateCheck(attachment, text.length, now);
    if (!rate.ok) {
      this.bump("frames_rate_limited");
      this.sendError(ws, "RATE_LIMITED", undefined, rate.retryAfterMs);
      return;
    }
    let message: unknown;
    try {
      message = JSON.parse(text);
    } catch {
      this.sendError(ws, "MALFORMED_CONTROL");
      return;
    }
    if (!isRecord(message) || typeof message["t"] !== "string") {
      this.sendError(ws, "MALFORMED_CONTROL");
      return;
    }
    if (attachment.r === "host") await this.onHostControl(ws, attachment, message, now);
    else if (attachment.r === "device" && attachment.d) await this.onDeviceControl(ws, attachment.d, message, now);
    else this.sendError(ws, "UNKNOWN_CONTROL");
  }

  private async onHostControl(
    ws: WebSocketLike,
    attachment: SocketAttachment,
    message: Record<string, unknown>,
    now: number,
  ) {
    const limits = this.deps.limits;
    switch (message["t"]) {
      case "hold.sync": {
        await this.sweep(now, true);
        this.sendExpiredAudit(ws, now);
        this.flushHeldTo(ws);
        if (attachment.s !== 1) ws.serializeAttachment({ ...attachment, s: 1 } satisfies SocketAttachment);
        return;
      }
      case "ack": {
        const acks = message["acks"];
        if (
          !Array.isArray(acks) ||
          acks.length > limits.maxAcksPerMessage ||
          !acks.every(
            (a) =>
              isRecord(a) &&
              typeof a["deviceId"] === "string" &&
              DEVICE_ID_PATTERN.test(a["deviceId"]) &&
              typeof a["dedupeKey"] === "string" &&
              DEDUPE_KEY_PATTERN.test(a["dedupeKey"]),
          )
        ) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        let delivered = 0;
        let unknown = 0;
        for (const ack of acks as { deviceId: string; dedupeKey: string }[]) {
          const row = this.store.markDelivered(ack.deviceId, ack.dedupeKey, now);
          if (!row) {
            unknown += 1;
            continue;
          }
          delivered += 1;
          this.notifyDevice(row);
        }
        this.bump("frames_delivered", delivered);
        if (delivered > 0) {
          this.deps.logger.log("hold.delivered", { count: delivered });
          // A drain turns up to a full queue into tombstones at once; enforce the cap now.
          const pruned = this.store.prune(now, limits);
          if (pruned > 0) this.bump("rows_pruned", pruned);
        }
        this.send(ws, { t: "ack.result", delivered, unknown });
        return;
      }
      case "allowlist.sync": {
        const generation = message["generation"];
        const devices = message["devices"];
        if (
          !isNonNegativeInt(generation) ||
          !Array.isArray(devices) ||
          devices.length > limits.maxAllowlistDevices ||
          !devices.every(
            (d) =>
              isRecord(d) &&
              typeof d["deviceId"] === "string" &&
              DEVICE_ID_PATTERN.test(d["deviceId"]) &&
              typeof d["jkt"] === "string" &&
              JKT_PATTERN.test(d["jkt"]),
          )
        ) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        const next = new Map((devices as { deviceId: string; jkt: string }[]).map((d) => [d.deviceId, d.jkt]));
        const toRevoke: string[] = [];
        const rekeyed: string[] = [];
        for (const deviceId of this.store.listDeviceIds()) {
          const current = this.store.getDevice(deviceId);
          const nextJkt = next.get(deviceId);
          if (nextJkt === undefined) toRevoke.push(deviceId);
          else if (current && current.jkt !== nextJkt) rekeyed.push(deviceId);
        }
        this.ctx.storage.transactionSync(() => {
          for (const deviceId of toRevoke) this.revokeInStore(deviceId, now);
          // A key change invalidates sessions *and* frames held under the old key (fail closed).
          for (const deviceId of rekeyed) {
            const refused = this.store.refuseDevice(deviceId, "HOST_REVOKED");
            if (refused > 0) this.bump("frames_refused", refused);
          }
          for (const [deviceId, jkt] of next) this.store.upsertDevice(deviceId, jkt, now);
          this.store.setMeta("allowlist_generation", String(generation));
          this.store.deleteMeta("allowlist_stale");
        });
        for (const deviceId of [...toRevoke, ...rekeyed]) this.closeDeviceSockets(deviceId, "HOST_REVOKED");
        this.deps.logger.log("allowlist.synced", { count: next.size });
        this.send(ws, { t: "allowlist.ok", generation, devices: next.size, revoked: toRevoke.length });
        return;
      }
      case "allowlist.revoke": {
        const deviceId = message["deviceId"];
        if (typeof deviceId !== "string" || !DEVICE_ID_PATTERN.test(deviceId)) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        this.ctx.storage.transactionSync(() => this.revokeInStore(deviceId, now));
        this.closeDeviceSockets(deviceId, "HOST_REVOKED");
        this.send(ws, {
          t: "allowlist.ok",
          generation: Number(this.store.getMeta("allowlist_generation") ?? "0"),
          devices: this.store.listDeviceIds().length,
          revoked: 1,
        });
        return;
      }
      case "pairing.open": {
        const handle = message["pairingHandle"];
        const ttlMs = message["ttlMs"];
        if (
          typeof handle !== "string" ||
          !PAIRING_HANDLE_PATTERN.test(handle) ||
          !isNonNegativeInt(ttlMs) ||
          ttlMs === 0 ||
          ttlMs > limits.maxPairingIntentTtlMs
        ) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        // Handles are single-use: reopening an existing one is refused.
        if (
          this.store.getPairingIntent(handle) !== null ||
          this.store.countOpenPairingIntents(now) >= limits.maxOpenPairingIntents
        ) {
          this.sendError(ws, "PAIRING_UNAVAILABLE");
          return;
        }
        this.store.openPairingIntent(handle, now + ttlMs);
        this.deps.logger.log("pairing.opened");
        this.send(ws, { t: "pairing.ok", pairingHandle: handle, state: "open" });
        return;
      }
      case "pairing.approve": {
        const handle = message["pairingHandle"];
        const deviceId = message["deviceId"];
        const jkt = message["jkt"];
        if (
          typeof handle !== "string" ||
          !PAIRING_HANDLE_PATTERN.test(handle) ||
          typeof deviceId !== "string" ||
          !DEVICE_ID_PATTERN.test(deviceId) ||
          typeof jkt !== "string" ||
          !JKT_PATTERN.test(jkt)
        ) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        const intent = this.store.getPairingIntent(handle);
        if (!intent || intent.consumedAt !== null || intent.expiresAt <= now) {
          this.sendError(ws, "PAIRING_UNAVAILABLE");
          return;
        }
        if (this.store.listDeviceIds().length >= limits.maxAllowlistDevices && !this.store.getDevice(deviceId)) {
          this.sendError(ws, "CONNECTION_LIMIT");
          return;
        }
        // Consume the intent and activate the device atomically. Approving an
        // existing deviceId under a new key is a re-key: same fail-closed path as
        // allowlist.sync (old-key sessions closed, old-key held frames refused).
        const previous = this.store.getDevice(deviceId);
        const rekeyed = previous !== null && previous.jkt !== jkt;
        this.ctx.storage.transactionSync(() => {
          this.store.consumePairingIntent(handle, now);
          if (rekeyed) {
            const refused = this.store.refuseDevice(deviceId, "HOST_REVOKED");
            if (refused > 0) this.bump("frames_refused", refused);
            this.buckets.forgetPrefix(`d:${deviceId}:`);
          }
          this.store.upsertDevice(deviceId, jkt, now);
        });
        if (rekeyed) this.closeDeviceSockets(deviceId, "HOST_REVOKED");
        for (const socket of this.openSockets(`pairing:${handle}`)) {
          if (readAttachment(socket)?.d === jkt) this.send(socket, { t: "pairing.approved", deviceId });
          this.safeClose(socket, CLOSE_CODES.NORMAL, "pairing complete");
        }
        this.deps.logger.log("pairing.approved");
        this.send(ws, { t: "pairing.ok", pairingHandle: handle, state: "approved" });
        return;
      }
      case "pairing.close": {
        const handle = message["pairingHandle"];
        if (typeof handle !== "string" || !PAIRING_HANDLE_PATTERN.test(handle)) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        this.store.consumePairingIntent(handle, now);
        for (const socket of this.openSockets(`pairing:${handle}`)) {
          this.safeClose(socket, CLOSE_CODES.PAIRING_CLOSED, "PAIRING_UNAVAILABLE");
        }
        this.send(ws, { t: "pairing.ok", pairingHandle: handle, state: "closed" });
        return;
      }
      case "wake.register": {
        const endpointRef = message["endpointRef"];
        const wakeCode = message["wakeCode"];
        if (!isValidEndpointRef(endpointRef) || typeof wakeCode !== "string" || !WAKE_CODE_PATTERN.test(wakeCode)) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        this.store.setMeta("wake_endpoint", endpointRef);
        this.store.setMeta("wake_code", wakeCode);
        this.send(ws, { t: "wake.ok", registered: true });
        return;
      }
      case "wake.clear": {
        this.store.deleteMeta("wake_endpoint");
        this.store.deleteMeta("wake_code");
        this.send(ws, { t: "wake.ok", registered: false });
        return;
      }
      case "diag.query": {
        this.flushCounters();
        this.send(ws, { t: "diag", counters: { ...this.counters }, gauges: this.gauges() });
        return;
      }
      default:
        this.sendError(ws, "UNKNOWN_CONTROL");
    }
  }

  private async onDeviceControl(ws: WebSocketLike, deviceId: string, message: Record<string, unknown>, now: number) {
    const limits = this.deps.limits;
    switch (message["t"]) {
      case "hold.query": {
        const dedupeKeys = message["dedupeKeys"];
        const cursor = message["cursor"];
        const limit = message["limit"];
        if (
          (dedupeKeys !== undefined && !isStringArray(dedupeKeys, limits.holdQueryPageSize, DEDUPE_KEY_PATTERN)) ||
          (cursor !== undefined && !isNonNegativeInt(cursor)) ||
          (limit !== undefined && (!isNonNegativeInt(limit) || limit === 0 || limit > limits.holdQueryPageSize))
        ) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        await this.sweep(now, true); // states are honest as of now, never stale-`held`
        const result = this.store.queryStates(deviceId, {
          ...(dedupeKeys !== undefined ? { dedupeKeys } : {}),
          ...(cursor !== undefined ? { cursor } : {}),
          limit: limit ?? limits.holdQueryPageSize,
        });
        this.send(ws, {
          t: "hold.states",
          items: result.items.map(toHoldStateItem),
          unknown: result.unknown,
          nextCursor: result.nextCursor,
        });
        return;
      }
      case "receipt.ack": {
        const dedupeKeys = message["dedupeKeys"];
        if (!isStringArray(dedupeKeys, limits.maxAcksPerMessage, DEDUPE_KEY_PATTERN)) {
          this.sendError(ws, "MALFORMED_CONTROL");
          return;
        }
        const acked = this.store.ackReceipts(deviceId, dedupeKeys, now);
        this.send(ws, { t: "receipt.ok", acked });
        return;
      }
      default:
        this.sendError(ws, "UNKNOWN_CONTROL");
    }
  }

  // ---------------------------------------------------------------------------
  // Expiry, pruning, alarms, wake triggers
  // ---------------------------------------------------------------------------

  private async sweep(now: number, force: boolean) {
    if (!force && this.lastSweepAt !== null && now - this.lastSweepAt < SWEEP_INTERVAL_MS) return;
    this.lastSweepAt = now;
    const expired = this.store.expireDue(now);
    if (expired.length > 0) {
      this.bump("frames_expired", expired.length);
      this.deps.logger.log("hold.expired", { count: expired.length });
      for (const row of expired) this.notifyDevice(row);
      const host = this.syncedHostSocket();
      if (host) this.sendExpiredAudit(host, now);
    }
    const pruned = this.store.prune(now, this.deps.limits);
    if (pruned > 0) this.bump("rows_pruned", pruned);
    this.store.pruneJti(now);
    this.store.prunePairingIntents(now, this.deps.limits.maxPairingIntentTtlMs);
    for (const socket of this.openSockets("pairing")) {
      if (!this.pairingIntentLive(readAttachment(socket)?.p, now)) {
        this.safeClose(socket, CLOSE_CODES.PAIRING_CLOSED, "PAIRING_UNAVAILABLE");
      }
    }
  }

  private async scheduleAlarm(now: number, fromAlarm: boolean) {
    const storage = this.ctx.storage;
    const nextExpiry = this.store.nextHeldExpiry();
    const hasRows = this.store.rowCount() > 0;
    const target = nextExpiry ?? (hasRows ? now + PRUNE_ALARM_INTERVAL_MS : null);
    if (target === null) {
      if (!fromAlarm) await storage.deleteAlarm();
      return;
    }
    const current = fromAlarm ? null : await storage.getAlarm();
    if (current === null || current > target) await storage.setAlarm(target);
  }

  private async maybeWake(now: number) {
    const endpointRef = this.store.getMeta("wake_endpoint");
    const wakeCode = this.store.getMeta("wake_code");
    if (!endpointRef || !wakeCode) {
      this.bump("wake_unregistered");
      return;
    }
    const last = this.store.getMeta("wake_last_at");
    if (last !== null && now - Number(last) < this.deps.limits.wakeCooldownMs) {
      this.bump("wake_suppressed");
      this.deps.logger.log("wake.suppressed");
      return;
    }
    this.store.setMeta("wake_last_at", String(now));
    try {
      await this.deps.pushTrigger.trigger({ endpointRef }, buildWakePayload(wakeCode));
      this.bump("wake_sent");
      this.deps.logger.log("wake.sent");
    } catch {
      this.bump("wake_failed");
      this.deps.logger.log("wake.failed");
    }
  }

  private sendExpiredAudit(host: WebSocketLike, now: number) {
    for (let batch = 0; batch < MAX_AUDIT_BATCHES; batch += 1) {
      const items = this.store.listExpiredForHostAudit(AUDIT_BATCH);
      if (items.length === 0) return;
      if (!this.send(host, { t: "hold.expired", items })) return; // retried on the next sync
      this.store.markHostNotified(items, now);
    }
  }

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  private hostId(): string | null {
    if (this.boundHostId === null) this.boundHostId = this.store.getMeta("host_id");
    return this.boundHostId;
  }

  private recordJti(jkt: string, jti: string, now: number): boolean {
    const limits = this.deps.limits;
    return this.store.recordJti(
      jkt,
      jti,
      now + limits.dpopMaxAgeMs + limits.dpopMaxFutureSkewMs,
      limits.maxJtiEntries,
    );
  }

  private revokeInStore(deviceId: string, now: number) {
    this.store.removeDevice(deviceId, now, this.deps.limits.maxRevokedDevices);
    const refused = this.store.refuseDevice(deviceId, "HOST_REVOKED");
    if (refused > 0) this.bump("frames_refused", refused);
    this.buckets.forgetPrefix(`d:${deviceId}:`);
    this.deps.logger.log("device.revoked", { count: refused });
  }

  private closeDeviceSockets(deviceId: string, reason: RelayErrorCode) {
    for (const socket of this.openSockets(`device:${deviceId}`)) {
      this.safeClose(socket, CLOSE_CODES.REVOKED, reason);
    }
  }

  private rateCheck(attachment: SocketAttachment, bytes: number, now: number) {
    const rate = this.deps.limits.rate;
    const entries: { key: string; spec: BucketSpec; amount: number }[] = [
      { key: "do:f", spec: rate.hostFrames, amount: 1 },
      { key: "do:b", spec: rate.hostBytes, amount: bytes },
    ];
    if (attachment.r === "device") {
      entries.push(
        { key: `d:${attachment.d}:f`, spec: rate.deviceFrames, amount: 1 },
        { key: `d:${attachment.d}:b`, spec: rate.deviceBytes, amount: bytes },
      );
    } else if (attachment.r === "pairing") {
      entries.push({ key: `p:${attachment.d}:f`, spec: rate.pairingFrames, amount: 1 });
    }
    return this.buckets.takeAll(entries, now);
  }

  private notifyDevice(row: HeldRow) {
    for (const socket of this.openSockets(`device:${row.deviceId}`)) {
      this.sendReceipt(socket, row, false, row.state === "delivered");
    }
  }

  private sendReceipt(ws: WebSocketLike, row: HeldRow, duplicate: boolean, forwarded: boolean) {
    this.send(ws, {
      t: "hold.receipt",
      deliveryAttempts: row.deliveryAttempts,
      dedupeKey: row.dedupeKey,
      commandId: row.commandId,
      state: row.state,
      duplicate,
      forwarded,
      arrivedAt: row.arrivedAt,
      expiresAt: row.expiresAt,
      deliveredAt: row.deliveredAt,
      expiredAt: row.expiredAt,
      reason: row.reason,
    });
  }

  private gauges(): Record<string, number> {
    const held = this.store.heldTotals();
    return {
      queue_depth: held.frames,
      held_bytes: held.bytes,
      tombstones: this.store.tombstoneCount(),
      host_online: this.hostSocket() ? 1 : 0,
      device_sockets: this.openSockets("device").length,
      pairing_sockets: this.openSockets("pairing").length,
      allowlist_devices: this.store.listDeviceIds().length,
      jti_entries: this.store.jtiCount(),
      rate_buckets: this.buckets.size,
      db_bytes: this.ctx.storage.sql.databaseSize,
    };
  }

  private openSockets(tag: string): WebSocketLike[] {
    return this.ctx.getWebSockets(tag).filter((ws) => ws.readyState === WS_OPEN);
  }

  private hostSocket(): WebSocketLike | null {
    return this.openSockets("host")[0] ?? null;
  }

  private syncedHostSocket(): WebSocketLike | null {
    const host = this.hostSocket();
    return host && readAttachment(host)?.s === 1 ? host : null;
  }

  private send(ws: WebSocketLike, message: RelayControl): boolean {
    try {
      ws.send(JSON.stringify(message));
      return true;
    } catch {
      this.bump("send_failures");
      return false;
    }
  }

  private sendError(ws: WebSocketLike, code: RelayErrorCode, ref?: FrameRef, retryAfterMs?: number) {
    this.bump(`error_${code}`);
    this.deps.logger.log("frame.refused", { code });
    this.send(ws, {
      t: "error",
      code,
      message: RELAY_ERROR_MESSAGES[code],
      ...(ref ? { ref } : {}),
      ...(retryAfterMs !== undefined && retryAfterMs < Number.MAX_SAFE_INTEGER ? { retryAfterMs } : {}),
    });
  }

  private refuse(code: RelayErrorCode): Response {
    const response = errorResponse(code);
    // Refusals are counted in memory and persisted with the next real write, so
    // a flood of unauthenticated attempts costs no SQLite writes.
    this.bump("ingress_refused", 1, false);
    this.bump(`error_${code}`, 1, false);
    this.deps.logger.log("socket.refused", { code, status: response.status });
    return response;
  }

  private safeClose(ws: WebSocketLike, code: number, reason: string) {
    try {
      ws.close(code, reason);
    } catch {
      // already closed
    }
  }

  private bump(name: string, delta = 1, persist = true) {
    if (delta === 0) return;
    this.counters[name] = (this.counters[name] ?? 0) + delta;
    if (persist) this.countersDirty = true;
  }

  private flushCounters() {
    if (!this.countersDirty || !this.schemaReady) return;
    this.store.saveCounters(this.counters);
    this.countersDirty = false;
  }

  private async run<T>(fn: () => Promise<T>): Promise<T> {
    try {
      return await fn();
    } finally {
      this.flushCounters();
    }
  }
}
