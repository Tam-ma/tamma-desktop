/**
 * The MCP servers the person adds to Tamma (Settings → Connectors → MCP servers), as the page
 * sees them: metadata only. Agents reach these servers only through Tamma's own `tamma`
 * server, and each call is decided by the turn's approvals; a harness never sees a server's
 * command, address, variables, headers or keys.
 *
 * A value marked secret goes to the daemon once and becomes a secret reference (#125): saved
 * to this computer's keychain, or pointing at the person's own keychain item or 1Password item.
 * The daemon never sends a secret value back; the page shows only where it is kept.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import { looksLikeOnePasswordReference } from "../secrets/secrets";

export type McpKind = "stdio" | "http" | "sse";
export type SecretProviderId = "os_keychain" | "one_password";

/** One variable or header as the daemon lists it. A secret has no value. */
export interface McpSlotView {
  name: string;
  secret: boolean;
  /** The plain value (credential-shaped text already redacted by the daemon). */
  value: string | null;
  provider: SecretProviderId | null;
  /** The person's own item (`service/account` or `op://…`); null for a value Tamma saved. */
  reference: string | null;
  savedByTamma: boolean;
}

export type SignInPhase = "waiting" | "done" | "failed" | null;

export interface McpServerView {
  name: string;
  kind: McpKind;
  enabled: boolean;
  connected: boolean;
  toolCount: number | null;
  lastError: string | null;
  command: string | null;
  args: string[];
  env: McpSlotView[];
  url: string | null;
  headers: McpSlotView[];
  oauth: boolean;
  signedIn: boolean;
  signIn: SignInPhase;
  signInError: string | null;
}

export interface McpServerList {
  servers: McpServerView[];
  maxServers: number;
}

const KINDS = new Set<McpKind>(["stdio", "http", "sse"]);
const PROVIDERS = new Set<SecretProviderId>(["os_keychain", "one_password"]);

function slot(raw: unknown): McpSlotView | null {
  const o = obj(raw);
  const name = sOrNull(o["name"]);
  if (!name) return null;
  const secret = b(o["secret"]);
  const provider = s(o["provider"]) as SecretProviderId;
  return {
    name,
    secret,
    value: secret ? null : s(o["value"]),
    provider: secret && PROVIDERS.has(provider) ? provider : null,
    reference: secret ? sOrNull(o["reference"]) : null,
    savedByTamma: secret && b(o["saved_by_tamma"]),
  };
}

function signIn(raw: unknown): { phase: SignInPhase; error: string | null } {
  const o = obj(raw);
  const state = o["state"];
  if (state === "waiting" || state === "done" || state === "failed") {
    return { phase: state, error: state === "failed" ? sOrNull(o["error"]) : null };
  }
  return { phase: null, error: null };
}

/** Reads `mcp.servers.list` (or one server from add / update / set_enabled). */
export function normalizeMcpServer(raw: unknown): McpServerView | null {
  const o = obj(raw);
  const name = sOrNull(o["name"]);
  const kind = s(o["kind"]) as McpKind;
  if (!name || !KINDS.has(kind)) return null;
  const sign = signIn(o["sign_in"]);
  return {
    name,
    kind,
    enabled: o["enabled"] !== false,
    connected: b(o["connected"]),
    toolCount: nOrNull(o["tool_count"]),
    lastError: sOrNull(o["last_error"]),
    command: sOrNull(o["command"]),
    args: arr(o["args"]).filter((a): a is string => typeof a === "string"),
    env: arr(o["env"]).map(slot).filter((x): x is McpSlotView => x !== null),
    url: sOrNull(o["url"]),
    headers: arr(o["headers"]).map(slot).filter((x): x is McpSlotView => x !== null),
    oauth: b(o["oauth"]),
    signedIn: b(o["signed_in"]),
    signIn: sign.phase,
    signInError: sign.error,
  };
}

export function normalizeMcpServers(raw: unknown): McpServerList {
  const o = obj(raw);
  return {
    servers: arr(o["servers"]).map(normalizeMcpServer).filter((x): x is McpServerView => x !== null),
    maxServers: n(o["max_servers"], 32),
  };
}

/** What `mcp_server_test` found: the tools, or why it couldn't connect. */
export function normalizeTools(raw: unknown): string[] {
  return arr(obj(raw)["tools"])
    .map((t) => sOrNull(obj(t)["name"]))
    .filter((x): x is string => x !== null);
}

// ---------------------------------------------------------------------------
// Credentials: which names and values are kept as secrets
// ---------------------------------------------------------------------------

const CREDENTIAL_WORDS = /(^|_|-)(KEY|APIKEY|API_KEY|TOKEN|SECRET|PASSWORD|PASSWD|PASS|PWD|AUTH|AUTHORIZATION|CREDENTIALS?|PAT|COOKIE|SESSION|BEARER|PRIVATE)(_|-|$)/i;
const SECRET_HEADERS = new Set(["authorization", "proxy-authorization", "x-api-key", "api-key", "cookie"]);

/** Whether a variable or header name holds a credential (the daemon keeps it secret). */
export function looksLikeCredentialName(name: string, header = false): boolean {
  const t = name.trim();
  if (!t) return false;
  if (header && SECRET_HEADERS.has(t.toLowerCase())) return true;
  return CREDENTIAL_WORDS.test(t.replace(/([a-z])([A-Z])/g, "$1_$2"));
}

const TOKEN_PREFIXES = /^(sk-|sk_|pk_live_|rk_|ghp_|gho_|ghu_|ghs_|ghr_|github_pat_|glpat-|xox[abpors]-|AKIA|ASIA|AIza|ya29\.|npm_|pypi-|shpat_|lin[_]api_|Bearer\s+\S{8,}|Basic\s+\S{8,})/;

/** Whether a value looks like a key or token, whatever its name. */
export function looksLikeCredentialValue(value: string): boolean {
  const v = value.trim();
  if (v.length < 12 || /\s/.test(v.replace(/^(Bearer|Basic)\s+/, ""))) return false;
  if (TOKEN_PREFIXES.test(v)) return true;
  // A long run of mixed letters and digits with no spaces: a random key.
  return v.length >= 24 && /^[A-Za-z0-9_\-+/=.]+$/.test(v) && /[0-9]/.test(v) && /[A-Za-z]/.test(v) && !/^[a-z]+(-[a-z]+)*$/.test(v) && !v.includes("/");
}

/** A keychain reference `service/account` (never one of Tamma's own services). */
export function looksLikeKeychainReference(v: string): boolean {
  const m = /^([A-Za-z0-9._-]{1,128})\/(.{1,256})$/.exec(v.trim());
  return !!m && !m[1]!.toLowerCase().startsWith("app.tamma.desktop");
}

// ---------------------------------------------------------------------------
// The editor's draft and what it sends
// ---------------------------------------------------------------------------

/** How a row's value is given. `saved` keeps the secret already saved (no new value). */
export type SlotMode = "plain" | "secret" | "one_password" | "keychain" | "saved";

export interface SlotDraft {
  name: string;
  mode: SlotMode;
  /** The typed value (plain or secret). Cleared from the page once sent. */
  value: string;
  /** `op://…` or `service/account`. */
  reference: string;
  /** Where the kept secret is (for `saved`): shown, never edited. */
  savedWhere: string | null;
}

export interface McpDraft {
  /** The server being edited; null for a new one. */
  editing: string | null;
  name: string;
  kind: McpKind;
  enabled: boolean;
  command: string;
  /** One argument per line. */
  args: string;
  env: SlotDraft[];
  url: string;
  headers: SlotDraft[];
  oauth: boolean;
}

export function emptySlot(): SlotDraft {
  return { name: "", mode: "plain", value: "", reference: "", savedWhere: null };
}

export function emptyDraft(kind: McpKind = "stdio"): McpDraft {
  return { editing: null, name: "", kind, enabled: true, command: "", args: "", env: [], url: "", headers: [], oauth: false };
}

function slotDraft(v: McpSlotView): SlotDraft {
  if (!v.secret) return { name: v.name, mode: "plain", value: v.value ?? "", reference: "", savedWhere: null };
  return {
    name: v.name,
    mode: "saved",
    value: "",
    reference: v.reference ?? "",
    savedWhere: v.savedByTamma ? "os_keychain" : (v.provider ?? null),
  };
}

export function draftFromServer(v: McpServerView): McpDraft {
  return {
    editing: v.name,
    name: v.name,
    kind: v.kind,
    enabled: v.enabled,
    command: v.command ?? "",
    args: v.args.join("\n"),
    env: v.env.map(slotDraft),
    url: v.url ?? "",
    headers: v.headers.map(slotDraft),
    oauth: v.oauth,
  };
}

/** One row as `daemon_call` takes it (`McpSlotInput`). */
export interface McpSlotWire {
  name: string;
  value?: string;
  secret?: boolean;
  provider?: SecretProviderId;
  reference?: string;
  keep?: boolean;
}

/** One server as `daemon_call` takes it (`McpServerInput`). */
export interface McpServerWire {
  name: string;
  kind: McpKind;
  enabled?: boolean;
  command?: string;
  args?: string[];
  env?: McpSlotWire[];
  url?: string;
  headers?: McpSlotWire[];
  oauth?: boolean;
}

/** Why the draft can't be sent yet, as a message key with its values; null when it can. */
export interface DraftProblem {
  key:
    | "mcp.error.name"
    | "mcp.error.command"
    | "mcp.error.url"
    | "mcp.error.rowName"
    | "mcp.error.rowValue"
    | "mcp.error.opReference"
    | "mcp.error.keychainReference"
    | "mcp.error.plainCredential"
    | "mcp.error.duplicate";
  values?: Record<string, string>;
}

const NAME_RE = /^[A-Za-z0-9-]+(_[A-Za-z0-9-]+)*$/;

export function validServerName(name: string): boolean {
  const t = name.trim();
  return t.length > 0 && t.length <= 64 && NAME_RE.test(t) && !t.includes("__") && t.toLowerCase() !== "tamma";
}

function rowProblem(r: SlotDraft, header: boolean, seen: Set<string>): DraftProblem | null {
  const name = r.name.trim();
  if (!name) return { key: "mcp.error.rowName" };
  const k = header ? name.toLowerCase() : name;
  if (seen.has(k)) return { key: "mcp.error.duplicate", values: { name } };
  seen.add(k);
  switch (r.mode) {
    case "secret":
      return r.value.trim() ? null : { key: "mcp.error.rowValue", values: { name } };
    case "one_password":
      return looksLikeOnePasswordReference(r.reference) ? null : { key: "mcp.error.opReference", values: { name } };
    case "keychain":
      return looksLikeKeychainReference(r.reference) ? null : { key: "mcp.error.keychainReference", values: { name } };
    case "plain":
      return looksLikeCredentialName(name, header) || looksLikeCredentialValue(r.value)
        ? { key: "mcp.error.plainCredential", values: { name } }
        : null;
    case "saved":
      return null;
  }
}

export function draftProblem(d: McpDraft): DraftProblem | null {
  if (!validServerName(d.name)) return { key: "mcp.error.name" };
  if (d.kind === "stdio" && !d.command.trim()) return { key: "mcp.error.command" };
  if (d.kind !== "stdio" && !/^(https:\/\/|http:\/\/(127\.0\.0\.1|localhost|\[::1\])(:|\/|$))/i.test(d.url.trim())) {
    return { key: "mcp.error.url" };
  }
  const seen = new Set<string>();
  for (const r of d.kind === "stdio" ? d.env : d.headers) {
    const p = rowProblem(r, d.kind !== "stdio", seen);
    if (p) return p;
  }
  return null;
}

function slotWire(r: SlotDraft): McpSlotWire {
  const name = r.name.trim();
  switch (r.mode) {
    case "plain":
      return { name, value: r.value };
    case "secret":
      return { name, value: r.value, secret: true };
    case "one_password":
      return { name, provider: "one_password", reference: r.reference.trim() };
    case "keychain":
      return { name, provider: "os_keychain", reference: r.reference.trim() };
    case "saved":
      return { name, secret: true, keep: true };
  }
}

/** The draft as `mcp_server_add` / `mcp_server_update` take it. */
export function draftToWire(d: McpDraft): McpServerWire {
  const base: McpServerWire = { name: d.name.trim(), kind: d.kind, enabled: d.enabled };
  if (d.kind === "stdio") {
    return {
      ...base,
      command: d.command.trim(),
      args: d.args.split("\n").map((a) => a.trim()).filter((a) => a.length > 0),
      env: d.env.map(slotWire),
    };
  }
  return { ...base, url: d.url.trim(), headers: d.headers.map(slotWire), oauth: d.oauth };
}

/** Each typed value of the draft, to take out of any error shown. */
export function typedValues(d: McpDraft): string[] {
  return [...d.env, ...d.headers].map((r) => r.value.trim()).filter((v) => v.length >= 4);
}

/** A new row's mode for a name typed in: a credential name starts as a secret. */
export function modeForName(name: string, header: boolean, current: SlotMode): SlotMode {
  if (current === "plain" && looksLikeCredentialName(name, header)) return "secret";
  return current;
}

// ---------------------------------------------------------------------------
// Import of a pasted `mcpServers` JSON
// ---------------------------------------------------------------------------

export interface ImportServerPreview {
  name: string;
  kind: McpKind | null;
  /** Values saved to this computer's keychain (by name). */
  secrets: string[];
  /** Values that are 1Password references, kept as references. */
  references: string[];
  /** Why it can't be added, when it can't. */
  problem: "noCommandOrUrl" | "notObject" | null;
}

export interface ImportPreview {
  servers: ImportServerPreview[];
  /** The JSON to send: credential values marked secret, 1Password references as references. */
  json: string;
}

export type ImportError = "invalidJson" | "noServers";

type Slots = Record<string, unknown>;

/** Marks each credential in `slots` and records it in `preview`. */
function convertSlots(raw: unknown, header: boolean, preview: ImportServerPreview): Slots | undefined {
  if (raw === undefined || raw === null) return undefined;
  const slots = obj(raw);
  const out: Slots = {};
  for (const [name, v] of Object.entries(slots)) {
    if (typeof v !== "string") {
      out[name] = v;
      continue;
    }
    if (looksLikeOnePasswordReference(v)) {
      out[name] = { reference: { provider: "one_password", reference: v.trim() } };
      preview.references.push(name);
    } else if (v.trim() && (looksLikeCredentialName(name, header) || looksLikeCredentialValue(v))) {
      out[name] = { value: v, secret: true };
      preview.secrets.push(name);
    } else {
      out[name] = v;
    }
  }
  return out;
}

/**
 * Reads a pasted `{"mcpServers": {...}}` (or `servers`, or the bare map), as Claude Code,
 * Cursor and VS Code write it, and prepares what to send: every credential value is marked
 * secret (saved to this computer's keychain), and `op://` values become 1Password references.
 */
export function prepareImport(text: string): ImportPreview | ImportError {
  let doc: unknown;
  try {
    doc = JSON.parse(text);
  } catch {
    return "invalidJson";
  }
  const top = obj(doc);
  const map = obj(top["mcpServers"] ?? top["servers"] ?? doc);
  const names = Object.keys(map);
  if (names.length === 0) return "noServers";
  const servers: ImportServerPreview[] = [];
  const converted: Record<string, unknown> = {};
  for (const name of names) {
    const spec = map[name];
    const preview: ImportServerPreview = { name, kind: null, secrets: [], references: [], problem: null };
    servers.push(preview);
    if (typeof spec !== "object" || spec === null || Array.isArray(spec)) {
      preview.problem = "notObject";
      converted[name] = spec;
      continue;
    }
    const o = { ...(spec as Record<string, unknown>) };
    if (typeof o["command"] === "string") {
      preview.kind = "stdio";
      const env = convertSlots(o["env"], false, preview);
      if (env) o["env"] = env;
    } else if (typeof o["url"] === "string" || typeof o["serverUrl"] === "string") {
      const ty = s(o["type"] ?? o["transport"]).toLowerCase();
      const url = s(o["url"] ?? o["serverUrl"]);
      preview.kind = ty === "sse" || (!ty && /\/sse\/?$/.test(url)) ? "sse" : "http";
      const headers = convertSlots(o["headers"], true, preview);
      if (headers) o["headers"] = headers;
    } else {
      preview.problem = "noCommandOrUrl";
    }
    converted[name] = o;
  }
  return { servers, json: JSON.stringify({ mcpServers: converted }) };
}

/** What `mcp.servers.import` reports: the servers added and those skipped, with why. */
export function normalizeImportResult(raw: unknown): { added: string[]; skipped: { name: string; reason: string }[] } {
  const o = obj(raw);
  return {
    added: arr(o["added"]).map((x) => s(obj(x)["name"])).filter((x) => x.length > 0),
    skipped: arr(o["skipped"]).map((x) => ({ name: s(obj(x)["name"]), reason: s(obj(x)["reason"]) })),
  };
}

/** The sign-in page from `mcp_server_oauth_start`, only when it is a secure web link. */
export function mcpAuthorizeUrl(raw: unknown): string | null {
  const url = sOrNull(obj(raw)["url"]);
  if (!url) return null;
  try {
    return new URL(url).protocol === "https:" ? url : null;
  } catch {
    return null;
  }
}
