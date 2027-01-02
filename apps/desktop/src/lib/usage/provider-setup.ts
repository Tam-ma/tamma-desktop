/**
 * Wave 13D: normalizers for guided provider setup, official sign-in tracking and streaming
 * turn approvals. Daemon payloads are untrusted, so every reader is defensive and nothing
 * here ever holds a credential: sign-in happens in the provider's own flow inside tammad.
 */
import { buildEditApprovalPreview } from "../approvals/edit-preview";
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";

/** `cannot_run`: the account's setup can't run with the installed tool (`auth.code` says why). */
export type AuthState = "authenticated" | "required" | "not_needed" | "unknown" | "cannot_run";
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
  auth: { state: AuthState; detail: string; method: string | null; code: string | null };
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
  /** Waits for the code from the Google page (`provider_login_submit_code`). */
  awaitingCode: boolean;
  detail: string;
  verified: boolean;
}

const AUTH_STATES: readonly AuthState[] = ["authenticated", "required", "not_needed", "unknown", "cannot_run"];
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
    awaitingCode: v["awaiting_code"] === true,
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
    auth: { state: oneOf(auth["state"], AUTH_STATES, "unknown"), detail: s(auth["detail"]), method: sOrNull(auth["method"]), code: sOrNull(auth["code"]) },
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

function approvalHint(value: unknown): PendingApproval["hint"] {
  const { run, ask, refuse } = obj(value);
  const probability = (v: unknown): v is number => typeof v === "number" && v >= 0 && v <= 1;
  if (probability(run) && probability(ask) && probability(refuse) && Math.abs(run + ask + refuse - 1) <= 1e-6) {
    return { run, ask, refuse };
  }
}

/** One thing a project check runs that changed since it was pinned (#244). */
export interface CheckChange {
  /** `scripts.<name>`, a package.json field, or a project-relative file path. */
  item: string;
  kind: "added" | "removed" | "changed" | "unreadable";
  /** A script's pinned text and its text now, when the change is to a script. */
  before: string | null;
  after: string | null;
}

function checkChanges(value: unknown): CheckChange[] {
  const kinds = ["added", "removed", "changed", "unreadable"] as const;
  return arr(value).flatMap((x) => {
    const c = obj(x);
    const kind = kinds.find((k) => k === c["kind"]);
    const item = s(c["item"]);
    if (!kind || !item) return [];
    const text = (v: unknown) => (typeof v === "string" ? v : null);
    return [{ item, kind, before: text(c["before"]), after: text(c["after"]) }];
  });
}

/** A host the card may offer to remember for the project (H6). */
export interface NetGrantHost {
  host: string;
  port: number | null;
}

function netGrant(value: unknown): NetGrantHost[] {
  return arr(value).flatMap((x) => {
    const h = obj(x);
    const host = s(h["host"]).trim().toLowerCase();
    if (!host || host.length > 253 || !/^[a-z0-9.-]+$/.test(host)) return [];
    const port = nOrNull(h["port"]);
    return [{ host, port: port !== null && Number.isInteger(port) && port > 0 && port < 65536 ? port : null }];
  });
}

/** The rule that made the Orchestrator pass an agent's ask to the person. */
export type RouteRule = "above_dial" | "always_ask" | "guard_needs_person" | "unclear" | "agent_question";
const ROUTE_RULES: readonly RouteRule[] = ["above_dial", "always_ask", "guard_needs_person", "unclear", "agent_question"];

/** What kind of ask it is, when the Orchestrator tells it apart by that rather than by the rule. */
export type RouteKind = "always_ask" | "unclear" | "unseeable_value" | "agent_question";
const ROUTE_KINDS: readonly RouteKind[] = ["always_ask", "unclear", "unseeable_value", "agent_question"];

/** Which agent and step asked, and the rule (and kind, when it has one) that sent the ask to the person. */
export interface ApprovalRouting {
  rule: RouteRule;
  kind: RouteKind | null;
  role: string | null;
  stage: string | null;
}

/**
 * The card's line for why it asks: a change of user or privileges as that (its rule stays the
 * guard's), else the kind when the ask has one, else the rule. Only an ask the model was asked
 * is `unclear`; one it never was (no judge, too large) is `always_ask`.
 */
export function routeLineKey(routing: ApprovalRouting, elevated = false): `approval.route.${RouteRule | RouteKind | "elevated"}` {
  return elevated ? "approval.route.elevated" : `approval.route.${routing.kind ?? routing.rule}`;
}

function approvalRouting(value: unknown): ApprovalRouting | null {
  const r = obj(value);
  if (r["to"] !== "person") return null;
  const rule = ROUTE_RULES.find((x) => x === r["rule"]);
  if (!rule) return null;
  const by = obj(r["askedBy"]);
  const word = (x: unknown) => {
    const t = s(x).trim();
    return t && t.length <= 64 && /^[A-Za-z0-9_.:-]+$/.test(t) ? t : null;
  };
  const kind = ROUTE_KINDS.find((x) => x === r["kind"]) ?? null;
  return { rule, kind, role: word(by["role"]), stage: word(by["stageId"]) ?? word(by["phase"]) };
}

/**
 * The guards whose ask the card names in plain words (`reason_code`, as
 * `DECISION.APPROVAL.REQUESTED` records it). `dial` and `always_asks` are not here: the
 * route's own words already say them.
 */
export const APPROVAL_REASONS = [
  "git_outside_run",
  "shell_outside_checkout",
  "outside_checkout",
  "protected_dependency",
  "check_changed",
  "extra_permissions",
  "non_posix_shell",
  "no_checkout",
  "read_only_step",
  "write_then_read",
  "access_floor",
  "spend_over_limit",
  "action_missing",
  "container_unread",
  "container_host",
  "unknown_tool",
  "tool_input_unseen",
] as const;
export type ApprovalReason = (typeof APPROVAL_REASONS)[number];

function approvalReason(value: unknown): ApprovalReason | null {
  return APPROVAL_REASONS.find((r) => r === value) ?? null;
}

const NO_SANDBOX_REASONS = [
  "unsupported_os",
  "startup_failed",
  "tool_unsupported",
  "turn_setup_failed",
] as const;

export type NoSandboxReason = (typeof NO_SANDBOX_REASONS)[number];

function noSandboxReason(value: unknown): NoSandboxReason | null {
  return NO_SANDBOX_REASONS.find((r) => r === value) ?? null;
}

export interface PendingApproval {
  /** The Orchestrator passed this agent's ask to the person: who asked and why. */
  routing?: ApprovalRouting;
  /** The guard that asked, when the card can name it in plain words. */
  reasonCode?: ApprovalReason;
  /** Present on shell approvals from turns running without Tamma's command sandbox. */
  noSandboxReason?: NoSandboxReason;
  hint?: { run: number; ask: number; refuse: number };
  /**
   * The request can be remembered for its project: `shape` is the value-free command shape
   * "Always allow" / "Always refuse" would remember. Absent: the request can never be remembered.
   */
  remember?: { shape: string };
  /** Hosts the person may approve for the project with "Allow and remember" (H6). */
  netGrant?: NetGrantHost[];
  /** What the project check in this request runs that changed since it was pinned. */
  checkChanges?: CheckChange[];
  /** The request changes the user or the privileges (`sudo`, `runas`, ...). */
  elevated?: true;
  turnId: string;
  requestId: string;
  toolName: string;
  /** A short, single-line summary used only when the prompt is collapsed. */
  summary: string;
  /** The complete, untruncated command or tool arguments so the operator can inspect everything before approving. */
  detail: string;
  expiresAt: number | null;
  /** When the agent asked (`requested_at_ms`): where its card sits in the main chat. */
  requestedAt?: number;
}

export interface TurnStreamEvent {
  seq: number;
  type: string;
  text: string | null;
  callId?: string;
  toolName?: string;
  toolSummary?: string;
  isError?: boolean;
  /** `net_caller_info`: a site asked for caller info and went on a list (H6). */
  netCallerInfo?: { list: "warn" | "block"; reason: string; sites: number };
  /** `store_write_failed`: the store keeps refusing answered approvals' records; `waiting` are kept (#590). */
  storeWriteFailed?: { waiting: number };
}

/** H6: one caller-info card (no host: the event names none). */
export interface CallerInfoNotice {
  id: string;
  projectId: string;
  list: "warn" | "block";
  reason: string;
  sites: number;
  /** When Desktop saw the event: where the card sits in the main chat. */
  at?: number;
}

export interface TurnPage {
  turnId: string;
  status: "running" | "completed" | "failed" | "cancelled";
  nextAfterSeq: number;
  hasMore: boolean;
  gap: boolean;
  events: TurnStreamEvent[];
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

/** Full, untruncated rendering of tool input for operator inspection before approval. */
export function formatApprovalInput(input: unknown): string {
  if (input === null || input === undefined) return "";
  if (typeof input === "string") return input;
  if (typeof input === "object" && !Array.isArray(input)) {
    const v = input as Record<string, unknown>;
    const command = typeof v["command"] === "string" ? v["command"] : null;
    if (command !== null && command.length > 0) {
      const args = Array.isArray(v["args"])
        ? v["args"].filter((a): a is string => typeof a === "string")
        : [];
      const fullCmd = args.length ? `${command} ${args.join(" ")}` : command;
      const extras: string[] = [];
      for (const [k, val] of Object.entries(v)) {
        if (k === "command" || k === "args" || val === null || val === undefined || val === "") continue;
        if (typeof val === "string") extras.push(`${k}: ${val}`);
        else if (typeof val === "number" || typeof val === "boolean") extras.push(`${k}: ${val}`);
      }
      return extras.length ? `${fullCmd}\n\n${extras.join("\n")}` : fullCmd;
    }
    for (const key of ["file_path", "path", "url", "query", "pattern"]) {
      const x = v[key];
      if (typeof x === "string" && x.length > 0 && Object.keys(v).length === 1) return x;
    }
  }
  try {
    return JSON.stringify(input, null, 2);
  } catch {
    return String(input);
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
    events: arr(v["events"]).map((x): TurnStreamEvent => {
      const e = obj(x);
      const ev = obj(e["event"]);
      const type = s(ev["type"]);
      const text = type === "text_delta" ? s(ev["text"]) : null;
      if (type === "tool_call_started") {
        return {
          seq: n(e["seq"]),
          type,
          text: null,
          callId: s(ev["call_id"]),
          toolName: s(ev["name"]),
          toolSummary: summarizeInput(ev["input"]),
        };
      }
      if (type === "tool_call_completed") {
        return {
          seq: n(e["seq"]),
          type,
          text: null,
          callId: s(ev["call_id"]),
          isError: b(ev["is_error"]),
        };
      }
      if (type === "net_caller_info") {
        const list = ev["list"] === "block" ? "block" : "warn";
        return { seq: n(e["seq"]), type, text: null, netCallerInfo: { list, reason: s(ev["reason"]), sites: Math.max(1, n(ev["sites"])) } };
      }
      if (type === "store_write_failed") {
        return { seq: n(e["seq"]), type, text: null, storeWriteFailed: { waiting: n(ev["waiting"]) } };
      }
      return { seq: n(e["seq"]), type, text };
    }),
    approvals: arr(v["pending_approvals"]).flatMap((x) => {
      const p = obj(x);
      const req = obj(p["request"]);
      const requestId = s(req["request_id"]);
      if (!requestId) return [];
      const toolName = s(req["tool_name"], "tool");
      const editPreview = buildEditApprovalPreview(toolName, req["input"]);
      const summary = editPreview ? editPreview.summaryPath : summarizeInput(req["input"]);
      const detail = formatApprovalInput(req["input"]) || summary;
      const hint = approvalHint(p["hint"]);
      const changes = checkChanges(p["check_changes"]);
      const grant = netGrant(p["net_grant"]);
      const shape = s(obj(p["remember"])["shape"]).trim();
      const routing = approvalRouting(p["routing"]);
      const reasonCode = approvalReason(p["reason_code"]);
      const noSandbox = noSandboxReason(p["no_sandbox_reason"]);
      const requestedAt = nOrNull(p["requested_at_ms"]);
      return [{ ...(routing ? { routing } : {}), ...(reasonCode ? { reasonCode } : {}), ...(noSandbox ? { noSandboxReason: noSandbox } : {}), ...(hint ? { hint } : {}), ...(changes.length ? { checkChanges: changes } : {}), ...(grant.length ? { netGrant: grant } : {}), ...(shape ? { remember: { shape } } : {}), ...(p["elevated"] === true ? { elevated: true as const } : {}), turnId, requestId, toolName, summary, detail, expiresAt: nOrNull(p["expires_at_ms"]), ...(requestedAt !== null ? { requestedAt } : {}) }];
    }),
  };
}
