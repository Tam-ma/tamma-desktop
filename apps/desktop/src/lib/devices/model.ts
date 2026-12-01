/**
 * Domain types, defensive wire normalizers, and formatting helpers for
 * Epic D7 mobile companion pairing and device management (`tamma-saqr`).
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { Locale } from "../i18n/i18n.svelte";

export type DeviceStatus = "active" | "revoked" | "repair_required";
export type DeviceKind = "phone" | "desktop";
export type RemoteRouteKind = "lan" | "tailscale" | "tunnel" | "relay";

const DEVICE_STATUSES: readonly DeviceStatus[] = ["active", "revoked", "repair_required"];
const DEVICE_KINDS: readonly DeviceKind[] = ["phone", "desktop"];
const ROUTE_KINDS: readonly RemoteRouteKind[] = ["lan", "tailscale", "tunnel", "relay"];

export interface PairedDevice {
  deviceId: string;
  label: string;
  platform: string;
  deviceKind?: DeviceKind;
  peerRoute?: string | null;
  jkt: string;
  noiseFingerprint: string;
  generation: number;
  status: DeviceStatus;
  approvedAt: number;
  revokedAt: number | null;
  lastSeenAt: number | null;
  envelopeEpoch: number;
  pushEnabled: boolean;
  repairRequired: boolean;
  activeSessions: number;
}

export interface PendingPairingRequest {
  requestId: string;
  deviceId: string;
  label: string;
  platform: string;
  deviceKind?: DeviceKind;
  jktPrefix: string;
  /** 4-char Crockford base32 SAS from `device.pair.pending`; null until hydrated from RPC. */
  sas: string | null;
  expiresAt: number | null;
  requestedAt: number;
}

export interface PeerConnectChallenge {
  pairingId: string;
  sas: string;
  remoteHostId: string;
  route: string;
  expiresAt: number;
}

export interface PairingInvitation {
  invitationId: string;
  uri: string;
  expiresAt: number;
  ttlMs: number;
  hostId: string;
  signingFingerprint: string;
  noiseFingerprint: string;
}

export interface RemoteRouteInfo {
  kind: RemoteRouteKind;
  address: string;
  healthy: boolean;
  latencyMs: number | null;
  lastProbeMs: number | null;
}

export interface RemoteStatus {
  protocol: number;
  hostId: string;
  signingFingerprint: string;
  noiseFingerprint: string;
  routes: RemoteRouteInfo[];
  activeRoute: RemoteRouteKind | null;
  routeGeneration: number;
  sessions: number;
  devices: {
    active: number;
    revoked: number;
    repairRequired: number;
    pending: number;
  };
  remotePty: boolean;
}

export interface RemoteTransportSettings {
  lanEnabled: boolean;
  lanBind?: string;
  lanPort?: number;
  relayEnabled: boolean;
  relayUrl: string;
}

export const DEFAULT_RELAY_URL = "https://tamma-relay.tamma.workers.dev";

export const DEFAULT_REMOTE_TRANSPORT_SETTINGS: RemoteTransportSettings = {
  lanEnabled: false,
  relayEnabled: false,
  relayUrl: "",
};

/** Default pairing invitation TTL (5 minutes, mirrors `tamma_saqr::qr::PAIRING_TTL_MS`). */
export const PAIRING_TTL_MS = 5 * 60_000;

function oneOf<T extends string>(v: unknown, allowed: readonly T[]): T | null {
  return typeof v === "string" && (allowed as readonly string[]).includes(v) ? (v as T) : null;
}

export function normalizePairedDevice(raw: unknown): PairedDevice | null {
  const o = obj(raw);
  const deviceId = sOrNull(o["deviceId"]) ?? sOrNull(o["device_id"]);
  if (!deviceId) return null;
  const status = oneOf(o["status"], DEVICE_STATUSES) ?? "active";
  const deviceKind = oneOf(o["deviceKind"] ?? o["device_kind"], DEVICE_KINDS) ?? "phone";
  const peerRoute = sOrNull(o["peerRoute"] ?? o["peer_route"]);
  return {
    deviceId,
    label: s(o["label"], deviceId),
    platform: s(o["platform"], "unknown"),
    deviceKind,
    peerRoute,
    jkt: s(o["jkt"]),
    noiseFingerprint: s(o["noiseFingerprint"]),
    generation: Math.max(0, Math.trunc(n(o["generation"], 1))),
    status,
    approvedAt: Math.max(0, n(o["approvedAt"], 0)),
    revokedAt: nOrNull(o["revokedAt"]),
    lastSeenAt: nOrNull(o["lastSeenAt"]),
    envelopeEpoch: Math.max(0, Math.trunc(n(o["envelopeEpoch"], 1))),
    pushEnabled: b(o["pushEnabled"]),
    repairRequired: b(o["repairRequired"]) || status === "repair_required",
    activeSessions: Math.max(0, Math.trunc(n(o["activeSessions"], 0))),
  };
}

export function normalizeDeviceList(raw: unknown): PairedDevice[] {
  const list = Array.isArray(raw) ? raw : arr(obj(raw)["devices"]);
  return list.map(normalizePairedDevice).filter((d): d is PairedDevice => d !== null);
}

export function normalizePendingPairing(raw: unknown): PendingPairingRequest | null {
  const o = obj(raw);
  const requestId = sOrNull(o["requestId"]) ?? sOrNull(o["request_id"]);
  const deviceId = sOrNull(o["deviceId"]) ?? sOrNull(o["device_id"]);
  if (!requestId || !deviceId) return null;
  return {
    requestId,
    deviceId,
    label: s(o["label"], deviceId),
    platform: s(o["platform"], "unknown"),
    deviceKind: oneOf(o["deviceKind"] ?? o["device_kind"], DEVICE_KINDS) ?? "phone",
    jktPrefix: s(o["jktPrefix"]),
    sas: sOrNull(o["sas"]),
    expiresAt: nOrNull(o["expiresAt"]),
    requestedAt: Math.max(0, n(o["requestedAt"], 0)),
  };
}

export function normalizePeerConnectChallenge(raw: unknown): PeerConnectChallenge | null {
  const o = obj(raw);
  const pairingId = sOrNull(o["pairingId"]);
  const sas = sOrNull(o["sas"]);
  const remoteHostId = sOrNull(o["remoteHostId"]);
  const route = sOrNull(o["route"]);
  const expiresAt = nOrNull(o["expiresAt"]);
  if (!pairingId || !sas || !remoteHostId || !route || expiresAt === null) return null;
  return { pairingId, sas, remoteHostId, route, expiresAt };
}

export function normalizePendingList(raw: unknown): PendingPairingRequest[] {
  const list = Array.isArray(raw) ? raw : arr(obj(raw)["pending"]);
  return list.map(normalizePendingPairing).filter((r): r is PendingPairingRequest => r !== null);
}

export function normalizePairingInvitation(raw: unknown): PairingInvitation | null {
  const o = obj(raw);
  const invitationId = sOrNull(o["invitationId"]);
  const uri = sOrNull(o["uri"]);
  const expiresAt = nOrNull(o["expiresAt"]);
  if (!invitationId || !uri || expiresAt === null) return null;
  return {
    invitationId,
    uri,
    expiresAt,
    ttlMs: Math.max(10_000, n(o["ttlMs"], PAIRING_TTL_MS)),
    hostId: s(o["hostId"]),
    signingFingerprint: s(o["signingFingerprint"]),
    noiseFingerprint: s(o["noiseFingerprint"]),
  };
}

export function normalizeRemoteStatus(raw: unknown): RemoteStatus | null {
  const o = obj(raw);
  const hostId = sOrNull(o["hostId"]);
  if (!hostId) return null;
  const routes: RemoteRouteInfo[] = arr(o["routes"]).flatMap((entry) => {
    const r = obj(entry);
    const kind = oneOf(r["kind"], ROUTE_KINDS);
    const address = sOrNull(r["address"]);
    if (!kind || !address) return [];
    return [
      {
        kind,
        address,
        healthy: b(r["healthy"]),
        latencyMs: nOrNull(r["latencyMs"]),
        lastProbeMs: nOrNull(r["lastProbeMs"]),
      },
    ];
  });
  const devs = obj(o["devices"]);
  return {
    protocol: Math.max(1, Math.trunc(n(o["protocol"], 1))),
    hostId,
    signingFingerprint: s(o["signingFingerprint"]),
    noiseFingerprint: s(o["noiseFingerprint"]),
    routes,
    activeRoute: oneOf(o["activeRoute"], ROUTE_KINDS),
    routeGeneration: Math.max(0, Math.trunc(n(o["routeGeneration"], 0))),
    sessions: Math.max(0, Math.trunc(n(o["sessions"], 0))),
    devices: {
      active: Math.max(0, Math.trunc(n(devs["active"], 0))),
      revoked: Math.max(0, Math.trunc(n(devs["revoked"], 0))),
      repairRequired: Math.max(0, Math.trunc(n(devs["repairRequired"], 0))),
      pending: Math.max(0, Math.trunc(n(devs["pending"], 0))),
    },
    remotePty: b(o["remotePty"]),
  };
}

/**
 * Extracts `remote.lan.enabled`, `remote.relay.enabled`, and `remote.relay.url`
 * from either `remote.config.get` (`{ lan, relay }`) or `config.resolve`
 * (`{ value: { remote: { lan, relay } } }`).
 */
export function extractRemoteTransportSettings(raw: unknown): RemoteTransportSettings {
  const root = obj(raw);
  const directRemote = root["lan"] !== undefined || root["relay"] !== undefined ? root : null;
  const value = obj(root["value"]);
  const remote = directRemote ?? obj(value["remote"]);
  const lan = obj(remote["lan"]);
  const relay = obj(remote["relay"]);
  const lanBind = sOrNull(lan["bind"]);
  const lanPort = nOrNull(lan["port"]);
  const rawUrl = typeof relay["url"] === "string" ? relay["url"] : DEFAULT_REMOTE_TRANSPORT_SETTINGS.relayUrl;
  return {
    lanEnabled: typeof lan["enabled"] === "boolean" ? lan["enabled"] : DEFAULT_REMOTE_TRANSPORT_SETTINGS.lanEnabled,
    ...(lanBind ? { lanBind } : {}),
    ...(lanPort !== null && Number.isInteger(lanPort) && lanPort > 0 && lanPort <= 65535 ? { lanPort } : {}),
    relayEnabled: typeof relay["enabled"] === "boolean" ? relay["enabled"] : DEFAULT_REMOTE_TRANSPORT_SETTINGS.relayEnabled,
    relayUrl: rawUrl,
  };
}

/** Validates an optional relay override URL (`""` clears/uses default; otherwise `https://` or `wss://`). */
export function validateRelayUrl(raw: string): { ok: true; normalized: string } | { ok: false; reason: "scheme" | "whitespace" | "length" } {
  const trimmed = raw.trim();
  if (trimmed === "") return { ok: true, normalized: "" };
  if (trimmed.length > 512) return { ok: false, reason: "length" };
  if (/\s/.test(trimmed) || [...trimmed].some((c) => c.charCodeAt(0) < 0x20 || c.charCodeAt(0) === 0x7f)) {
    return { ok: false, reason: "whitespace" };
  }
  if (!/^https:\/\/.+|^wss:\/\/.+/i.test(trimmed)) {
    return { ok: false, reason: "scheme" };
  }
  return { ok: true, normalized: trimmed };
}

export function remainingMs(expiresAtMs: number, nowMs: number): number {
  return Math.max(0, expiresAtMs - nowMs);
}

/** Formats remaining milliseconds as `M:SS` (e.g. `4:59`, `0:00`). */
export function formatCountdown(expiresAtMs: number, nowMs: number): string {
  const totalSeconds = Math.ceil(remainingMs(expiresAtMs, nowMs) / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

export function formatPlatform(platform: string): string {
  const p = platform.trim().toLowerCase();
  if (p === "ios") return "iOS";
  if (p === "android") return "Android";
  if (p === "ipados") return "iPadOS";
  if (p === "macos") return "macOS";
  if (p === "linux") return "Linux";
  if (p === "windows") return "Windows";
  return p ? p[0]!.toUpperCase() + p.slice(1) : "Unknown";
}

/** Splits a 4-character SAS code into individual display characters. */
export function formatSasChars(sas: string): string[] {
  return [...sas.trim().toUpperCase()];
}

export function formatDeviceTimestamp(ms: number | null, locale: Locale): string {
  if (!ms || !Number.isFinite(ms)) return "—";
  try {
    return new Intl.DateTimeFormat(locale === "ar" ? "ar-u-nu-latn" : "en-US", {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(new Date(ms));
  } catch {
    return new Date(ms).toISOString();
  }
}

export function sortDevices(devices: readonly PairedDevice[]): PairedDevice[] {
  const rank = (d: PairedDevice): number => {
    if (d.status === "active" && !d.repairRequired) return 0;
    if (d.status === "repair_required" || d.repairRequired) return 1;
    return 2;
  };
  return [...devices].sort((a, b) => {
    const r = rank(a) - rank(b);
    if (r !== 0) return r;
    if (a.activeSessions !== b.activeSessions) return b.activeSessions - a.activeSessions;
    return b.approvedAt - a.approvedAt;
  });
}
