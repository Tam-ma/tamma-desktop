/**
 * Wave 13D: normalizers for guided provider setup, official sign-in tracking and streaming
 * turn approvals. Daemon payloads are untrusted, so every reader is defensive and nothing
 * here ever holds a credential: sign-in happens in the provider's own flow inside tammad.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";

export type AuthState = "authenticated" | "required" | "not_needed" | "unknown";
export type LoginStatus = "pending" | "completed" | "failed" | "cancelled";

export interface SetupStep {
  id: string;
  title: string;
  detail: string;
  done: boolean;
}

export interface SetupReport {
  instanceId: string;
  provider: string;
  ready: boolean;
  auth: { state: AuthState; detail: string; method: string | null };
  loginMethod: string;
  binary: { program: string; installed: boolean; version: string | null } | null;
  endpoint: { baseUrl: string; loopback: boolean } | null;
  models: number;
  steps: SetupStep[];
  pendingLogin: LoginView | null;
}

export interface LoginView {
  loginId: string;
  instanceId: string;
  status: LoginStatus;
  verificationUri: string | null;
  userCode: string | null;
  detail: string;
  verified: boolean;
}

const AUTH_STATES: readonly AuthState[] = ["authenticated", "required", "not_needed", "unknown"];
const LOGIN_STATES: readonly LoginStatus[] = ["pending", "completed", "failed", "cancelled"];

function oneOf<T extends string>(v: unknown, allowed: readonly T[], fallback: T): T {
  return typeof v === "string" && (allowed as readonly string[]).includes(v) ? (v as T) : fallback;
}

/** Only https pages, or loopback http (local device flows), are ever shown as links. */
export function safeVerificationUri(raw: unknown): string | null {
  if (typeof raw !== "string" || raw.length === 0 || raw.length > 2048) return null;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.username || url.password) return null;
  const loopback = url.hostname === "localhost" || url.hostname === "127.0.0.1" || url.hostname === "[::1]";
  if (url.protocol === "https:" || (url.protocol === "http:" && loopback)) return url.toString();
  return null;
}

/** Device codes are short, uppercase-ish groups (`ABCD-EFGH`); anything else is dropped. */
export function safeUserCode(raw: unknown): string | null {
  if (typeof raw !== "string" || raw.length < 4 || raw.length > 24) return null;
  for (const ch of raw) {
    const ok = (ch >= "A" && ch <= "Z") || (ch >= "a" && ch <= "z") || (ch >= "0" && ch <= "9") || ch === "-";
    if (!ok) return null;
  }
  return raw;
}

export function normalizeLogin(raw: unknown): LoginView | null {
  const v = obj(raw);
  const loginId = s(v["login_id"]);
  if (!loginId) return null;
  return {
    loginId,
    instanceId: s(v["instance_id"]),
    status: oneOf(v["status"], LOGIN_STATES, "failed"),
    verificationUri: safeVerificationUri(v["verification_uri"]),
    userCode: safeUserCode(v["user_code"]),
    detail: s(v["detail"]),
    verified: b(v["verified"]),
  };
}

export function normalizeSetup(raw: unknown): SetupReport {
  const v = obj(raw);
  const auth = obj(v["auth"]);
  const bin = v["binary"] === undefined || v["binary"] === null ? null : obj(v["binary"]);
  const ep = v["endpoint"] === undefined || v["endpoint"] === null ? null : obj(v["endpoint"]);
  const login = v["login"];
  return {
    instanceId: s(v["instance_id"]),
    provider: s(v["provider"]),
    ready: b(v["ready"]),
    auth: { state: oneOf(auth["state"], AUTH_STATES, "unknown"), detail: s(auth["detail"]), method: sOrNull(auth["method"]) },
    loginMethod: typeof login === "string" ? login : s(obj(login)["kind"], "manual"),
    binary: bin ? { program: s(bin["program"]), installed: b(bin["installed"]), version: sOrNull(bin["version"]) } : null,
    endpoint: ep ? { baseUrl: s(ep["base_url"]), loopback: b(ep["loopback"]) } : null,
    models: n(v["models"]),
    steps: arr(v["steps"]).map((x) => {
      const st = obj(x);
      return { id: s(st["id"]), title: s(st["title"]), detail: s(st["detail"]), done: b(st["done"]) };
    }),
    pendingLogin: normalizeLogin(v["pending_login"]),
  };
}

// ---------------------------------------------------------------------------
// Streaming turns: pending approvals and the cursor-paged event buffer.
// ---------------------------------------------------------------------------

export interface PendingApproval {
  turnId: string;
  requestId: string;
  toolName: string;
  /** A short, single-line rendering of the tool input (never the raw object). */
  summary: string;
  expiresAt: number | null;
}

export interface TurnPage {
  turnId: string;
  status: "running" | "completed" | "failed" | "cancelled";
  nextAfterSeq: number;
  hasMore: boolean;
  gap: boolean;
  events: { seq: number; type: string; text: string | null }[];
  approvals: PendingApproval[];
}

const TURN_STATES = ["running", "completed", "failed", "cancelled"] as const;
const MAX_SUMMARY = 160;

/** Collapses whitespace and clips, without regexes (inputs are untrusted and unbounded). */
export function oneLine(text: string, max = MAX_SUMMARY): string {
  let out = "";
  let space = false;
  for (const ch of text) {
    const ws = ch === " " || ch === "\n" || ch === "\r" || ch === "\t";
    if (ws) {
      space = out.length > 0;
      continue;
    }
    if (space) out += " ";
    space = false;
    out += ch;
    if (out.length >= max) return `${out.slice(0, max - 1)}…`;
  }
  return out;
}

export function summarizeInput(input: unknown): string {
  const v = obj(input);
  for (const key of ["command", "file_path", "path", "url", "query", "pattern"]) {
    const x = v[key];
    if (typeof x === "string" && x) return oneLine(x);
  }
  if (typeof input === "string") return oneLine(input);
  try {
    return oneLine(JSON.stringify(input ?? null));
  } catch {
    return "";
  }
}

export function normalizeTurnPage(raw: unknown): TurnPage {
  const v = obj(raw);
  const turnId = s(v["turn_id"]);
  return {
    turnId,
    status: oneOf(v["status"], TURN_STATES, "running"),
    nextAfterSeq: n(v["next_after_seq"]),
    hasMore: b(v["has_more"]),
    gap: b(v["gap"]),
    events: arr(v["events"]).map((x) => {
      const e = obj(x);
      const ev = obj(e["event"]);
      const text = ev["type"] === "text_delta" ? s(ev["text"]) : null;
      return { seq: n(e["seq"]), type: s(ev["type"]), text };
    }),
    approvals: arr(v["pending_approvals"]).flatMap((x) => {
      const p = obj(x);
      const req = obj(p["request"]);
      const requestId = s(req["request_id"]);
      if (!requestId) return [];
      return [{ turnId, requestId, toolName: s(req["tool_name"], "tool"), summary: summarizeInput(req["input"]), expiresAt: nOrNull(p["expires_at_ms"]) }];
    }),
  };
}
