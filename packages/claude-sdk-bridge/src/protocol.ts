/**
 * Tamma ⇄ `@tamma/claude-sdk-bridge` NDJSON protocol, version 2.
 *
 * v2 (#478): an `approval` frame can no longer rewrite a tool's input. Instead of a
 * freeform `updatedInput`, it may carry `stripDisableSandbox: true`, and the bridge
 * itself removes only `dangerouslyDisableSandbox` from the input the tool asked with.
 *
 * One JSON object per line in each direction. The Rust Claude driver
 * (`crates/tamma-providers/src/drivers/claude.rs`, `BridgeWire`) is the only
 * peer; both sides reject anything they do not understand.
 *
 * Inbound (driver → bridge):
 *   - `start`      exactly once, first: prompt, model, resume/fork, MCP servers and, on
 *                  restricted turns only, `allowedTools` / `maxTurns`
 *   - `user`       mid-turn steering text
 *   - `approval`   answer to an `approval_request`
 *   - `interrupt`  cancel the running turn
 *
 * Outbound (bridge → driver):
 *   - `ready`             protocol + SDK version handshake
 *   - `sdk_message`       a raw Agent SDK message (same shape as `claude --output-format stream-json`)
 *   - `approval_request`  the SDK's `canUseTool` callback, awaiting an `approval`
 *   - `error`             a fatal bridge/SDK failure (client-safe text)
 *   - `done`              the session ended
 */

import { Buffer } from "node:buffer";

export const PROTOCOL_VERSION = 2;

/** Upper bound on any single inbound line. */
export const MAX_LINE_BYTES = 4 * 1024 * 1024;

export interface McpStdioServer {
  readonly type: "stdio";
  readonly command: string;
  readonly args: readonly string[];
  readonly env: Readonly<Record<string, string>>;
  readonly cwd?: string;
  /** How long Claude Code waits for one of its tools, in ms. */
  readonly timeout?: number;
}

export interface McpRemoteServer {
  readonly type: "http" | "sse" | "streamable-http";
  readonly url: string;
  readonly headers?: Readonly<Record<string, string>>;
}

export type McpServerConfig = McpStdioServer | McpRemoteServer;

export interface ApprovedProjectEntries {
  readonly mcpServers: readonly string[];
  readonly pluginIds: readonly string[];
  readonly pluginPaths: readonly string[];
}

export interface StartFrame {
  readonly type: "start";
  readonly protocol: number;
  readonly prompt: string;
  readonly model: string;
  readonly resume: string | null;
  readonly forkSession: boolean;
  readonly mcpServers: Readonly<Record<string, McpServerConfig>>;
  readonly cwd: string | null;
  readonly claudeBinary: string | null;
  readonly includePartialMessages: boolean;
  /** An older bridge must reject turns that require local argument checks. */
  readonly requireToolApproval: boolean;
  /**
   * The turn runs in a private folder: load no user, project or local settings and no other
   * MCP servers, and start in the prompting mode. An older bridge must reject it.
   */
  readonly ownSettingsOnly: boolean;
  /** Claude Code settings (JSON) on top of the person's own: every tool asks. With them
   * the prompt waits for `proceed`. */
  readonly settings: string | null;
  /** Explicit settings sources (`["user"]` isolates project/local settings and `.mcp.json`). */
  readonly settingSources: readonly string[] | null;
  /** Ignore MCP servers outside `mcpServers` even on unrestricted turns. */
  readonly strictMcpConfig: boolean;
  /** Safe project instruction text appended to the system prompt when project settings are isolated. */
  readonly appendSystemPrompt: string | null;
  /** Explicitly approved project local plugin directories (`--plugin-dir` / `plugins`). */
  readonly pluginDirs: readonly string[];
  /** Explicitly approved project MCP servers and plugins allowed in `system/init`. */
  readonly approvedProjectEntries: ApprovedProjectEntries;
  /**
   * Tool allowlist (`[]` = no tools). `null` = unrestricted. Only sent on restricted turns;
   * when present it becomes the SDK's `tools` (available built-ins) and `allowedTools`
   * (pre-approved). Tamma refuses the others when it is asked about them.
   */
  readonly allowedTools: readonly string[] | null;
  /** Hard agentic turn budget (`>= 1`). `null` = unbounded. */
  readonly maxTurns: number | null;
}

/** Upper bound on allowlist entries (mirrors the Rust driver). */
export const MAX_ALLOWED_TOOLS = 64;
const TOOL_NAME = /^[A-Za-z0-9_.:*-]{1,128}$/;

export interface UserFrame {
  readonly type: "user";
  readonly text: string;
}

export interface ApprovalFrame {
  readonly type: "approval";
  readonly requestId: string;
  readonly behavior: "allow" | "deny";
  readonly scope?: "once" | "session";
  readonly message?: string;
  readonly updatedPermissions?: unknown;
  /** `true`: the allowed tool runs with its own input minus `dangerouslyDisableSandbox`
   * (Tamma never turns the sandbox off). Absent: the tool runs with its own input. The
   * driver cannot change any other part of the input. */
  readonly stripDisableSandbox?: true;
}

export interface InterruptFrame {
  readonly type: "interrupt";
}

/** The driver has seen the session's `settings`: the held prompt may go. */
export interface ProceedFrame {
  readonly type: "proceed";
}

export type InboundFrame = StartFrame | UserFrame | ApprovalFrame | InterruptFrame | ProceedFrame;

export type OutboundFrame =
  | { readonly type: "ready"; readonly protocol: number; readonly sdkVersion: string | null }
  /** The settings the session really runs with, and the version of its Claude Code; `null`
   * when they cannot be told. */
  | { readonly type: "settings"; readonly settings: unknown; readonly claudeVersion: string | null }
  | { readonly type: "sdk_message"; readonly message: unknown }
  | {
      readonly type: "approval_request";
      readonly requestId: string;
      readonly toolName: string;
      readonly input: unknown;
      readonly toolUseId: string | null;
      readonly suggestions: unknown;
    }
  | { readonly type: "error"; readonly message: string }
  | { readonly type: "done" };

/** Raised for any frame that does not match the protocol exactly. */
export class ProtocolError extends Error {
  override readonly name = "ProtocolError";
}

type Json = Record<string, unknown>;

function isObject(v: unknown): v is Json {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function str(o: Json, key: string, opts: { optional?: boolean; nullable?: boolean } = {}): string | null | undefined {
  const v = o[key];
  if (v === undefined) {
    if (opts.optional) return undefined;
    throw new ProtocolError(`missing field \`${key}\``);
  }
  if (v === null && opts.nullable) return null;
  if (typeof v !== "string") throw new ProtocolError(`field \`${key}\` must be a string`);
  return v;
}

function onlyKeys(o: Json, allowed: readonly string[]): void {
  for (const k of Object.keys(o)) {
    if (!allowed.includes(k)) throw new ProtocolError(`unknown field \`${k}\``);
  }
}

function parseMcpServers(v: unknown): Record<string, McpServerConfig> {
  if (v === undefined || v === null) return {};
  if (!isObject(v)) throw new ProtocolError("`mcpServers` must be an object");
  const out: Record<string, McpServerConfig> = {};
  for (const [name, raw] of Object.entries(v)) {
    if (!isObject(raw)) throw new ProtocolError(`MCP server \`${name}\` must be an object`);
    const kind = raw["type"];
    if (kind === "http" || kind === "sse" || kind === "streamable-http") {
      const url = raw["url"];
      if (typeof url !== "string" || (!url.startsWith("http://") && !url.startsWith("https://"))) {
        throw new ProtocolError(`MCP server \`${name}\` needs an http(s) url`);
      }
      const headers = raw["headers"];
      if (headers !== undefined && (!isObject(headers) || !Object.values(headers).every((h) => typeof h === "string"))) {
        throw new ProtocolError(`MCP server \`${name}\` headers must map strings to strings`);
      }
      out[name] = {
        type: kind,
        url,
        ...(headers === undefined ? {} : { headers: headers as Record<string, string> }),
      };
      continue;
    }
    const command = raw["command"];
    const args = raw["args"] ?? [];
    const env = raw["env"] ?? {};
    const cwd = raw["cwd"];
    if (typeof command !== "string" || command.length === 0) {
      throw new ProtocolError(`MCP server \`${name}\` needs a command`);
    }
    if (!Array.isArray(args) || !args.every((a) => typeof a === "string")) {
      throw new ProtocolError(`MCP server \`${name}\` args must be strings`);
    }
    if (!isObject(env) || !Object.values(env).every((e) => typeof e === "string")) {
      throw new ProtocolError(`MCP server \`${name}\` env must map strings to strings`);
    }
    if (cwd !== undefined && (typeof cwd !== "string" || cwd.length === 0)) {
      throw new ProtocolError(`MCP server \`${name}\` cwd must be a non-empty string`);
    }
    const timeout = raw["timeout"];
    if (timeout !== undefined && (typeof timeout !== "number" || !Number.isSafeInteger(timeout) || timeout <= 0)) {
      throw new ProtocolError(`MCP server \`${name}\` timeout must be a positive integer`);
    }
    out[name] = {
      type: "stdio",
      command,
      args: args as string[],
      env: env as Record<string, string>,
      ...(cwd === undefined ? {} : { cwd }),
      ...(timeout === undefined ? {} : { timeout }),
    };
  }
  return out;
}

function parseStringArray(v: unknown, field: string, max: number): string[] {
  if (v === undefined || v === null) return [];
  if (!Array.isArray(v) || v.length > max || !v.every((item) => typeof item === "string" && item.length > 0)) {
    throw new ProtocolError(`\`${field}\` must be an array of at most ${max} non-empty strings`);
  }
  return v as string[];
}

function parseApprovedProjectEntries(v: unknown): ApprovedProjectEntries {
  if (v === undefined || v === null) {
    return { mcpServers: [], pluginIds: [], pluginPaths: [] };
  }
  if (!isObject(v)) throw new ProtocolError("`approvedProjectEntries` must be an object");
  onlyKeys(v, ["mcpServers", "pluginIds", "pluginPaths"]);
  return {
    mcpServers: parseStringArray(v["mcpServers"], "approvedProjectEntries.mcpServers", 64),
    pluginIds: parseStringArray(v["pluginIds"], "approvedProjectEntries.pluginIds", 64),
    pluginPaths: parseStringArray(v["pluginPaths"], "approvedProjectEntries.pluginPaths", 64),
  };
}

function parseStart(o: Json): StartFrame {
  onlyKeys(o, [
    "type",
    "protocol",
    "prompt",
    "model",
    "resume",
    "forkSession",
    "mcpServers",
    "cwd",
    "claudeBinary",
    "includePartialMessages",
    "allowedTools",
    "requireToolApproval",
    "ownSettingsOnly",
    "settings",
    "settingSources",
    "strictMcpConfig",
    "appendSystemPrompt",
    "pluginDirs",
    "approvedProjectEntries",
    "maxTurns",
  ]);
  const protocol = o["protocol"];
  if (protocol !== PROTOCOL_VERSION) {
    throw new ProtocolError(`unsupported protocol version ${String(protocol)}`);
  }
  if (o["requireToolApproval"] !== undefined && o["requireToolApproval"] !== true) {
    throw new ProtocolError("requireToolApproval must be true when supplied");
  }
  if (o["ownSettingsOnly"] !== undefined && o["ownSettingsOnly"] !== true) {
    throw new ProtocolError("ownSettingsOnly must be true when supplied");
  }
  if (o["strictMcpConfig"] !== undefined && o["strictMcpConfig"] !== true) {
    throw new ProtocolError("strictMcpConfig must be true when supplied");
  }
  const forkSession = o["forkSession"] ?? false;
  const partial = o["includePartialMessages"] ?? true;
  if (typeof forkSession !== "boolean" || typeof partial !== "boolean") {
    throw new ProtocolError("`forkSession` and `includePartialMessages` must be booleans");
  }
  const resume = str(o, "resume", { optional: true, nullable: true }) ?? null;
  if (forkSession && resume === null) {
    throw new ProtocolError("`forkSession` requires `resume`");
  }
  return {
    type: "start",
    protocol,
    prompt: str(o, "prompt") as string,
    model: str(o, "model") as string,
    resume,
    forkSession,
    mcpServers: parseMcpServers(o["mcpServers"]),
    cwd: str(o, "cwd", { optional: true, nullable: true }) ?? null,
    claudeBinary: str(o, "claudeBinary", { optional: true, nullable: true }) ?? null,
    includePartialMessages: partial,
    requireToolApproval: o["requireToolApproval"] === true,
    ownSettingsOnly: o["ownSettingsOnly"] === true,
    settings: str(o, "settings", { optional: true, nullable: true }) ?? null,
    settingSources: parseSettingSources(o["settingSources"]),
    strictMcpConfig: o["strictMcpConfig"] === true,
    appendSystemPrompt: str(o, "appendSystemPrompt", { optional: true, nullable: true }) ?? null,
    pluginDirs: parseStringArray(o["pluginDirs"], "pluginDirs", 64),
    approvedProjectEntries: parseApprovedProjectEntries(o["approvedProjectEntries"]),
    allowedTools: parseAllowedTools(o["allowedTools"]),
    maxTurns: parseMaxTurns(o["maxTurns"]),
  };
}

const VALID_SETTING_SOURCES = new Set(["user", "project", "local"]);

function parseSettingSources(v: unknown): string[] | null {
  if (v === undefined || v === null) return null;
  if (!Array.isArray(v) || v.length > 3) {
    throw new ProtocolError("`settingSources` must be an array of at most 3 source names");
  }
  for (const s of v) {
    if (typeof s !== "string" || !VALID_SETTING_SOURCES.has(s)) {
      throw new ProtocolError("`settingSources` entries must be `user`, `project`, or `local`");
    }
  }
  return v as string[];
}

function parseAllowedTools(v: unknown): string[] | null {
  if (v === undefined || v === null) return null;
  if (!Array.isArray(v) || v.length > MAX_ALLOWED_TOOLS) {
    throw new ProtocolError(`\`allowedTools\` must be an array of at most ${MAX_ALLOWED_TOOLS} names`);
  }
  for (const t of v) {
    if (typeof t !== "string" || !TOOL_NAME.test(t)) {
      throw new ProtocolError("`allowedTools` entries must be 1-128 chars of [A-Za-z0-9_.:*-]");
    }
  }
  return v as string[];
}

function parseMaxTurns(v: unknown): number | null {
  if (v === undefined || v === null) return null;
  if (typeof v !== "number" || !Number.isInteger(v) || v < 1 || v > 65_535) {
    throw new ProtocolError("`maxTurns` must be an integer from 1 to 65535");
  }
  return v;
}

function parseApproval(o: Json): ApprovalFrame {
  onlyKeys(o, ["type", "requestId", "behavior", "scope", "message", "updatedPermissions", "stripDisableSandbox"]);
  const behavior = o["behavior"];
  if (behavior !== "allow" && behavior !== "deny") {
    throw new ProtocolError("`behavior` must be `allow` or `deny`");
  }
  const scope = o["scope"];
  if (scope !== undefined && scope !== "once" && scope !== "session") {
    throw new ProtocolError("`scope` must be `once` or `session`");
  }
  const message = str(o, "message", { optional: true });
  const strip = o["stripDisableSandbox"];
  if (strip !== undefined && strip !== true) {
    throw new ProtocolError("`stripDisableSandbox` must be true when supplied");
  }
  if (strip === true && behavior !== "allow") {
    throw new ProtocolError("`stripDisableSandbox` only applies to `allow`");
  }
  return {
    type: "approval",
    requestId: str(o, "requestId") as string,
    behavior,
    ...(scope === undefined ? {} : { scope }),
    ...(message === undefined || message === null ? {} : { message }),
    ...(o["updatedPermissions"] === undefined ? {} : { updatedPermissions: o["updatedPermissions"] }),
    ...(strip === true ? { stripDisableSandbox: true as const } : {}),
  };
}

/** Parses and strictly validates one inbound line. */
export function parseInbound(line: string): InboundFrame {
  if (Buffer.byteLength(line, "utf8") > MAX_LINE_BYTES) throw new ProtocolError("frame too large");
  let raw: unknown;
  try {
    raw = JSON.parse(line);
  } catch {
    throw new ProtocolError("frame is not valid JSON");
  }
  if (!isObject(raw)) throw new ProtocolError("frame must be a JSON object");
  switch (raw["type"]) {
    case "start":
      return parseStart(raw);
    case "user":
      onlyKeys(raw, ["type", "text"]);
      return { type: "user", text: str(raw, "text") as string };
    case "approval":
      return parseApproval(raw);
    case "interrupt":
      onlyKeys(raw, ["type"]);
      return { type: "interrupt" };
    case "proceed":
      onlyKeys(raw, ["type"]);
      return { type: "proceed" };
    default:
      throw new ProtocolError(`unknown frame type \`${String(raw["type"])}\``);
  }
}

/** Serializes one outbound frame as a single line. */
export function encodeOutbound(frame: OutboundFrame): string {
  return `${JSON.stringify(frame)}\n`;
}
