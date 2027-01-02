/**
 * The slice of `@anthropic-ai/claude-agent-sdk` this bridge uses, typed
 * structurally so the package typechecks and tests without the SDK installed
 * (it is an optional peer dependency).
 */
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";

/** An SDK message (`system`, `assistant`, `user`, `stream_event`, `result`, …). */
export interface SdkMessage {
  readonly type: string;
  readonly [key: string]: unknown;
}

/** A streaming-input user message. */
export interface SdkUserMessage {
  readonly type: "user";
  readonly message: {
    readonly role: "user";
    readonly content: ReadonlyArray<{ readonly type: "text"; readonly text: string }>;
  };
  readonly parent_tool_use_id: null;
  readonly session_id: string;
}

export type PermissionResult =
  | {
      readonly behavior: "allow";
      readonly updatedInput: Record<string, unknown>;
      readonly updatedPermissions?: unknown;
    }
  | { readonly behavior: "deny"; readonly message: string; readonly interrupt?: boolean };

export interface CanUseToolContext {
  readonly signal: AbortSignal;
  readonly suggestions?: unknown;
  readonly toolUseID?: string;
}

export type CanUseTool = (
  toolName: string,
  input: Record<string, unknown>,
  context: CanUseToolContext,
) => Promise<PermissionResult>;

export interface SdkOptions {
  readonly model?: string;
  readonly resume?: string;
  readonly forkSession?: boolean;
  readonly mcpServers?: Record<
    string,
    | { type: "stdio"; command: string; args: string[]; env: Record<string, string>; cwd?: string; timeout?: number }
    | { type: "http" | "sse" | "streamable-http"; url: string; headers?: Record<string, string> }
  >;
  readonly plugins?: ReadonlyArray<{ type: "local"; path: string }>;
  readonly cwd?: string;
  readonly pathToClaudeCodeExecutable?: string;
  readonly includePartialMessages: boolean;
  /** Built-in tools that exist in the session (`[]` = none). */
  readonly tools?: string[];
  /** Tools that run without a permission prompt. */
  readonly allowedTools?: string[];
  /** Hard bound on agentic turns. */
  readonly maxTurns?: number;
  /** Filesystem settings sources to load (`[]` = none). */
  readonly settingSources?: string[];
  /** Ignore MCP servers not passed in `mcpServers`. */
  readonly strictMcpConfig?: boolean;
  /** Extra Claude Code flags, by name without `--`. */
  readonly extraArgs?: Record<string, string | null>;
  /** Permission mode (`default` prompts through `canUseTool`). */
  readonly permissionMode?: "default";
  readonly canUseTool: CanUseTool;
  readonly abortController: AbortController;
}

export interface SdkQuery extends AsyncIterable<SdkMessage> {
  interrupt?(): Promise<void>;
  /** The settings the session really runs with, and where each comes from. */
  getSettings?(): Promise<unknown>;
}

export interface SdkModule {
  query(args: { prompt: AsyncIterable<SdkUserMessage>; options: SdkOptions }): SdkQuery;
}

export const SDK_PACKAGE = "@anthropic-ai/claude-agent-sdk";

/** Narrows an imported module to the surface the bridge needs. */
export function asSdkModule(mod: unknown): SdkModule {
  const candidate = mod as { query?: unknown; default?: { query?: unknown } } | null;
  if (candidate && typeof candidate.query === "function") return candidate as SdkModule;
  if (candidate?.default && typeof candidate.default.query === "function") {
    return candidate.default as SdkModule;
  }
  throw new Error(`${SDK_PACKAGE} does not export query()`);
}

/** The version a Claude Code program says it is (`2.1.300 (Claude Code)`). */
export function versionOf(binary: string): Promise<string | null> {
  // The SDK runs a script with node, too.
  const [file, args] = /\.[cm]?js$/i.test(binary) ? [process.execPath, [binary]] : [binary, []];
  return new Promise((resolve) => {
    execFile(file, [...args, "--version"], { timeout: 30_000, windowsHide: true }, (error, stdout) => {
      resolve(error ? null : (/^\s*(\d+\.\d+\.\d+\S*)/.exec(stdout)?.[1] ?? null));
    });
  });
}

/** The version of the Claude Code the installed SDK brings with it. */
async function bundledVersion(specifier: string): Promise<string | null> {
  try {
    const manifest = new URL("package.json", import.meta.resolve(specifier));
    const version: unknown = JSON.parse(await readFile(manifest, "utf8")).claudeCodeVersion;
    return typeof version === "string" ? version : null;
  } catch {
    return null;
  }
}

/**
 * Loads the official SDK at runtime. The specifier is a variable so the
 * compiler never needs the SDK's types or presence.
 */
export async function loadInstalledSdk(): Promise<{
  sdk: SdkModule;
  version: string | null;
  claudeVersion: string | null;
}> {
  const specifier: string = SDK_PACKAGE;
  let mod: unknown;
  try {
    mod = await import(specifier);
  } catch {
    throw new Error(`${SDK_PACKAGE} is not installed; add it to use the agent_sdk transport`);
  }
  let version: string | null = null;
  try {
    const pkg = (await import(`${specifier}/package.json`, { with: { type: "json" } })) as {
      default?: { version?: unknown };
    };
    version = typeof pkg.default?.version === "string" ? pkg.default.version : null;
  } catch {
    version = null;
  }
  return { sdk: asSdkModule(mod), version, claudeVersion: await bundledVersion(specifier) };
}
