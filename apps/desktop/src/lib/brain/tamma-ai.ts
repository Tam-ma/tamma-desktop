/**
 * Wave 14C: normalizers for the Tamma AI (`brain.*`) ops. Daemon payloads are untrusted, so
 * every reader is defensive. Nothing here ever holds a seat credential or Brain directive
 * content — tammad never returns either.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { MessageKey } from "../i18n/catalog.en";

export type BrainMode = "free_basic_local" | "paid_tamma_ai";

/** Wave 16B browser sign-in lifecycle. */
export type BrainLoginState = "pending" | "completed" | "denied" | "expired" | "failed" | "cancelled";

/** The non-secret sign-in view tammad returns (never a device code or token). */
export interface BrainLogin {
  loginId: string;
  status: BrainLoginState;
  userCode: string | null;
  /** Only an `https://` (or loopback `http://`) link survives normalization. */
  verificationUri: string | null;
  verificationUriComplete: string | null;
  expiresAtMs: number | null;
  detail: string | null;
  reason: string | null;
  email: string | null;
  seatTier: SeatTier | null;
  tammaAiEnabled: boolean;
  deviceRegistered: boolean;
}

export type SeatTier = "free" | "pro" | "team" | "enterprise";

/** A Tamma AI engine: the full Brain, or Tamma AI Lite. */
export type BrainEngine = "full" | "lite";

export interface BrainStatus {
  mode: BrainMode;
  enabled: boolean;
  workflowConsent: boolean;
  brainUrl: string;
  deviceId: string;
  thumbprint: string;
  registered: boolean;
  /** Registered with the full Brain, which serves GitHub updates (also for a paid seat that chose Lite). */
  fullRegistered: boolean;
  signedIn: boolean;
  /** Stable signed-in account subject (`sub`/`user_id`), or `null` when signed out. */
  accountId?: string | null;
  email?: string | null;
  seatTier: SeatTier;
  /** The engine new runs use (a free seat: always Lite). */
  engine: BrainEngine;
  /** A paid seat's choice (`full` by default). */
  engineChoice: BrainEngine;
  /** Whether the choice applies: a paid seat, signed in. */
  engineChoosable: boolean;
  /** Whether the signed-in seat includes Tamma AI. */
  entitled: boolean;
  /** When the stored seat value expires (null when unknown or signed out). */
  seatExpiresAtMs: number | null;
  /** Whether tammad can renew the seat on its own. */
  seatRefreshable: boolean;
  /** Identity portal origin (safe link or empty). */
  authUrl: string;
  activeLogin: BrainLogin | null;
  activeRuns: number;
  /** This app uses another computer's sign-in: sign in, sign out, unlink and GitHub disconnect are refused. */
  borrowedSeat: boolean;
}

/** Guidance shown for structured Brain failures (i18n key suffixes). */
/** One question or approval a paused Tamma AI run waits on (`brain.run.pending`). */
export interface BrainWait {
  runId: string;
  /** Root run id when this wait belongs to a child sub-workflow. */
  rootRunId?: string | null;
  waitId: string;
  stageId: string;
  kind: "question" | "plan_decision" | "action_approval" | "escalation";
  question: string;
  options: { id: string; label: string }[];
  actionKey: string | null;
  expiresAtMs: number | null;
  binds?: string | null;
  planStageId?: string | null;
  planBody?: string | null;
  planSha256?: string | null;
  planTruncated?: boolean;
}

/** Open waits belonging to `brainRunId` itself or any of its child sub-workflows. */
export function waitsForBrainRun(waits: readonly BrainWait[], brainRunId: string): BrainWait[] {
  return waits.filter((w) => w.runId === brainRunId || w.rootRunId === brainRunId);
}

const WAIT_KINDS = new Set(["question", "plan_decision", "action_approval", "escalation"]);
const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
export const MAX_ANSWER_CHARS = 4000;

export function normalizeBrainWaits(v: unknown): BrainWait[] {
  return arr(obj(v)["pending"]).flatMap((raw) => {
    const o = obj(raw);
    const runId = s(o["run_id"]);
    const waitId = s(o["wait_id"]);
    if (!WORKFLOW_ID_RE.test(runId) || !WORKFLOW_ID_RE.test(waitId)) return [];
    const rawRoot = sOrNull(o["root_run_id"]);
    const rootRunId = rawRoot && WORKFLOW_ID_RE.test(rawRoot) && rawRoot !== runId ? rawRoot : null;
    const kind = s(o["kind"]);
    const rawBinds = sOrNull(o["binds"]);
    const binds = rawBinds && WORKFLOW_ID_RE.test(rawBinds) ? rawBinds : null;
    const rawPlanStage = sOrNull(o["plan_stage_id"]);
    const planStageId = rawPlanStage && WORKFLOW_ID_RE.test(rawPlanStage) ? rawPlanStage : null;
    const rawPlanBody = typeof o["plan_body"] === "string" && o["plan_body"].trim().length > 0 ? o["plan_body"] : null;
    const rawPlanSha = sOrNull(o["plan_sha256"]);
    const planSha256 = rawPlanSha && SHA256_HEX_RE.test(rawPlanSha) ? rawPlanSha : null;
    const planTruncated = o["plan_truncated"] === true;
    return [
      {
        runId,
        ...(rootRunId ? { rootRunId } : {}),
        waitId,
        stageId: s(o["stage_id"]),
        kind: (WAIT_KINDS.has(kind) ? kind : "question") as BrainWait["kind"],
        question: s(o["question"]).slice(0, 1000),
        options: arr(o["options"])
          .map((x) => ({ id: s(obj(x)["id"]), label: s(obj(x)["label"]).slice(0, 128) }))
          .filter((x) => WORKFLOW_ID_RE.test(x.id))
          .slice(0, 8),
        actionKey: sOrNull(o["action_key"]),
        expiresAtMs: (() => {
          const rawExpires = nOrNull(o["expires_at_ms"]);
          return rawExpires !== null && rawExpires > 0 ? rawExpires : null;
        })(),
        ...(binds ? { binds } : {}),
        ...(planStageId ? { planStageId } : {}),
        ...(rawPlanBody ? { planBody: rawPlanBody } : {}),
        ...(planSha256 ? { planSha256 } : {}),
        ...(planTruncated ? { planTruncated: true } : {}),
      },
    ];
  });
}

export type BrainGuidance =
  | "entitlement"
  | "retired"
  | "notAvailable"
  | "updateRequired"
  | "cell"
  | "signin"
  | "device"
  | "url"
  | "rateLimited"
  | "forbidden"
  | "providerRestrictions"
  | "noWorkspace"
  | "badRequest"
  | "offline"
  | null;

export const WORKFLOW_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;
export const MAX_RUN_TITLE_CHARS = 256;
export const MAX_RUN_SUMMARY_CHARS = 4000;

const KNOWN_RUN_STATUSES = new Set([
  "running",
  "waiting",
  "waiting_for_limits",
  "awaiting_children",
  "awaiting_human",
  "completed",
  "done",
  // The server said completed; Tamma's own check did not pass (`brain.run.status`).
  "not_done",
  "not_finished",
  "escalated",
  "halted",
  "retired",
  "failed",
  "rejected",
  "cancelled",
]);

export function runStatusKey(status: string): MessageKey {
  return KNOWN_RUN_STATUSES.has(status) ? `tammaAi.run.status.${status}` as MessageKey : "tammaAi.run.status.unknown";
}

const SEAT_TIERS = new Set<string>(["free", "pro", "team", "enterprise"]);
const LOGIN_STATES = new Set<string>(["pending", "completed", "denied", "expired", "failed", "cancelled"]);
const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]"]);

function engineOf(v: unknown): BrainEngine | null {
  return v === "full" || v === "lite" ? v : null;
}

function tierOf(v: unknown): SeatTier | null {
  return typeof v === "string" && SEAT_TIERS.has(v) ? (v as SeatTier) : null;
}

/**
 * Returns `raw` only if it is an `https://` URL (or plain `http://` on a loopback host) without
 * embedded credentials — anything else (`javascript:`, `data:`, remote `http:`…) is dropped.
 */
export function safeLink(raw: unknown): string | null {
  if (typeof raw !== "string" || raw.length === 0 || raw.length > 2048) return null;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.username !== "" || url.password !== "") return null;
  if (url.protocol === "https:") return url.href;
  if (url.protocol === "http:" && LOOPBACK_HOSTS.has(url.hostname)) return url.href;
  return null;
}

/** `{auth_url}/account` for the Upgrade / Manage plan link, or null when the origin is unsafe. */
export function accountUrl(authUrl: string): string | null {
  const base = safeLink(authUrl);
  if (!base) return null;
  return `${new URL(base).origin}/account`;
}

export function normalizeBrainLogin(v: unknown): BrainLogin | null {
  const o = obj(v);
  const loginId = s(o["login_id"]);
  const status = s(o["status"]);
  if (!loginId || !LOGIN_STATES.has(status)) return null;
  const code = sOrNull(o["user_code"]);
  const reason = sOrNull(o["reason"]);
  const email = sOrNull(o["email"]);
  return {
    loginId,
    status: status as BrainLoginState,
    userCode: code && code.length <= 32 ? code : null,
    verificationUri: safeLink(o["verification_uri"]),
    verificationUriComplete: safeLink(o["verification_uri_complete"]),
    expiresAtMs: nOrNull(o["expires_at_ms"]),
    detail: sOrNull(o["detail"]),
    reason: reason ? reason.trim().toLowerCase() : null,
    email: email && email.includes("@") && email.length <= 254 ? email.trim() : null,
    seatTier: tierOf(o["seat_tier"]),
    tammaAiEnabled: b(o["tamma_ai_enabled"]),
    deviceRegistered: b(o["device_registered"]),
  };
}

export function isReconnectingReason(reason: string | null | undefined): boolean {
  return reason === "device_revoked" || reason === "device_key_conflict";
}

export type DenialMessageKey =
  | "tammaAi.signIn.denied"
  | "tammaAi.signIn.denied.user"
  | "tammaAi.signIn.denied.deviceRevoked"
  | "tammaAi.signIn.denied.deviceKeyConflict"
  | "tammaAi.signIn.denied.deviceLimit"
  | "tammaAi.signIn.denied.accountUnavailable"
  | "tammaAi.signIn.denied.emailInUse"
  | "tammaAi.signIn.expired";

/** Maps a portal denial `reason` to a plain message key. Only explicit user denials report "declined in the browser". */
export function denialMessageKey(reason: string | null | undefined): DenialMessageKey {
  switch (reason?.trim().toLowerCase()) {
    case "user_denied":
    case "access_denied":
    case "denied_by_user":
    case "user_declined":
    case "declined":
      return "tammaAi.signIn.denied.user";
    case "device_revoked":
      return "tammaAi.signIn.denied.deviceRevoked";
    case "device_key_conflict":
      return "tammaAi.signIn.denied.deviceKeyConflict";
    case "device_limit_reached":
    case "too_many_devices":
      return "tammaAi.signIn.denied.deviceLimit";
    case "account_disabled":
    case "account_suspended":
    case "seat_inactive":
    case "plan_required":
    case "entitlement_required":
      return "tammaAi.signIn.denied.accountUnavailable";
    case "email_in_use":
      return "tammaAi.signIn.denied.emailInUse";
    case "expired":
    case "code_expired":
    case "expired_token":
      return "tammaAi.signIn.expired";
    default:
      return "tammaAi.signIn.denied";
  }
}

export function normalizeBrainStatus(v: unknown): BrainStatus {
  const o = obj(v);
  const enabled = b(o["tamma_ai_enabled"]);
  const signedIn = b(o["signed_in"]);
  const email = sOrNull(o["email"]);
  const registered = b(o["device_registered"]);
  const seatTier = tierOf(o["seat_tier"]) ?? "free";
  return {
    mode: enabled ? "paid_tamma_ai" : "free_basic_local",
    enabled,
    workflowConsent: b(o["workflow_consent"]),
    brainUrl: s(o["brain_url"]),
    deviceId: s(o["device_id"]),
    thumbprint: s(o["key_thumbprint"]),
    registered,
    // An older tammad has no engine choice: a paid seat's registration is the full Brain's.
    fullRegistered: o["full_registered"] === undefined ? registered && seatTier !== "free" : b(o["full_registered"]),
    signedIn,
    accountId: signedIn ? sOrNull(o["account_id"]) : null,
    email: signedIn && email && email.includes("@") && email.length <= 254 ? email.trim() : null,
    seatTier,
    engine: engineOf(o["engine"]) ?? "full",
    engineChoice: engineOf(o["engine_choice"]) ?? "full",
    engineChoosable: signedIn && b(o["engine_choosable"]),
    entitled: signedIn && b(o["tamma_ai_entitled"]),
    seatExpiresAtMs: signedIn ? nOrNull(o["seat_expires_at_ms"]) : null,
    seatRefreshable: signedIn && b(o["seat_refreshable"]),
    authUrl: safeLink(o["auth_url"]) ? s(o["auth_url"]) : "",
    activeLogin: normalizeBrainLogin(o["active_login"]),
    activeRuns: Math.max(0, n(o["active_runs"])),
    borrowedSeat: b(o["borrowed_seat"]),
  };
}

/** Maps a structured error code onto inline guidance. */
export function guidanceFor(code: string | null | undefined): BrainGuidance {
  switch (code) {
    case "ENTITLEMENT.TAMMA_AI_REQUIRED":
      return "entitlement";
    case "WORKFLOW.VERSION_RETIRED":
      return "retired";
    case "WORKFLOW.NOT_AVAILABLE":
      return "notAvailable";
    case "client_update_required":
    case "BRAIN.CLIENT_UPDATE_REQUIRED":
    case "TAMMA_AI.CLIENT_UPDATE_REQUIRED":
    case "PROTOCOL.UPDATE_REQUIRED":
      return "updateRequired";
    case "CELL.UNAVAILABLE":
    case "CELL.UPSTREAM_ERROR":
    case "BRAIN.UNAVAILABLE":
    case "BRAIN.UNREACHABLE":
    case "BRAIN.NETWORK":
    case "BRAIN.TIMEOUT":
      return "cell";
    case "BRAIN.NOT_SIGNED_IN":
    case "BRAIN.UNAUTHORIZED":
      return "signin";
    case "BRAIN.DEVICE_NOT_REGISTERED":
      return "device";
    case "BRAIN.INVALID_URL":
      return "url";
    case "BRAIN.RATE_LIMITED":
      return "rateLimited";
    case "BRAIN.FORBIDDEN":
      return "forbidden";
    case "BRAIN.RESTRICTIONS_UNENFORCED":
      return "providerRestrictions";
    case "BRAIN.NO_WORKSPACE":
      return "noWorkspace";
    case "BRAIN.BAD_REQUEST":
    case "DAEMON_OP.INVALID":
      return "badRequest";
    case "DAEMON.NOT_CONNECTED":
    case "DAEMON.CLOSED":
      return "offline";
    default:
      return null;
  }
}

/** Shortens a thumbprint for display (`abcd…wxyz`). */
export function shortThumb(t: string): string {
  return t.length > 12 ? `${t.slice(0, 6)}…${t.slice(-4)}` : t;
}
