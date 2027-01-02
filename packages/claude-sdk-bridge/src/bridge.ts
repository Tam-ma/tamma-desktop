import { lstatSync, readdirSync, realpathSync } from "node:fs";
import path from "node:path";
import {
  type ApprovalFrame,
  type ApprovedProjectEntries,
  type OutboundFrame,
  type StartFrame,
  PROTOCOL_VERSION,
  ProtocolError,
  parseInbound,
} from "./protocol.js";
import { AsyncQueue } from "./queue.js";
import {
  type CanUseTool,
  type PermissionResult,
  type SdkModule,
  type SdkOptions,
  type SdkQuery,
  type SdkUserMessage,
  versionOf,
} from "./sdk.js";

/** Grace between a cooperative interrupt and a hard abort. */
export const DEFAULT_INTERRUPT_GRACE_MS = 5_000;
const ERROR_BUDGET = 2_048;

export interface BridgeIo {
  /** Inbound lines from the Rust driver (stdin), without trailing newlines. */
  readonly lines: AsyncIterable<string>;
  /** Writes one outbound frame (stdout). */
  write(frame: OutboundFrame): void;
}

export interface BridgeOptions {
  readonly loadSdk: () => Promise<{ sdk: SdkModule; version: string | null; claudeVersion?: string | null }>;
  /** The version of the Claude Code at this path (`null`: it does not say). */
  readonly versionOf?: (binary: string) => Promise<string | null>;
  /** Denies a tool approval left open this long. Without it the driver decides how long. */
  readonly approvalTimeoutMs?: number;
  readonly interruptGraceMs?: number;
}

/** Client-safe, bounded error text. */
export function errorText(e: unknown): string {
  const raw = e instanceof Error ? e.message : String(e);
  return raw.length > ERROR_BUDGET ? `${raw.slice(0, ERROR_BUDGET)}…` : raw;
}

/** Ends a message that has an `@` in it or starts with a `/`. */
export const MESSAGE_END =
  "(End of message. A file named after an at sign is not attached: if the message asks you to look at it, read it with your tools.)";

/** A message attaches no file and runs no command: the agent reads the text as written, and
 * uses a file or a skill through a tool call. */
export function userMessage(text: string): SdkUserMessage {
  const blocks = text.includes("@") || text.trimStart().startsWith("/") ? [text, MESSAGE_END] : [text];
  return {
    type: "user",
    message: { role: "user", content: blocks.map((t) => ({ type: "text", text: t })) },
    parent_tool_use_id: null,
    session_id: "",
  };
}

/** Maps a validated `start` frame onto Agent SDK options. */
export function sdkOptions(start: StartFrame, canUseTool: CanUseTool, abortController: AbortController): SdkOptions {
  const mcpServers = Object.fromEntries(
    Object.entries(start.mcpServers).map(([name, s]) => [
      name,
      s.type === "stdio"
        ? {
            type: "stdio" as const,
            command: s.command,
            args: [...s.args],
            env: { ...s.env },
            ...(s.cwd === undefined ? {} : { cwd: s.cwd }),
            ...(s.timeout === undefined ? {} : { timeout: s.timeout }),
          }
        : {
            type: s.type,
            url: s.url,
            ...(s.headers === undefined ? {} : { headers: { ...s.headers } }),
          },
    ]),
  );
  const extraArgs: Record<string, string | null> = {};
  if (start.settings !== null) extraArgs["settings"] = start.settings;
  if (start.appendSystemPrompt !== null) extraArgs["append-system-prompt"] = start.appendSystemPrompt;
  const restrictedSources = start.allowedTools !== null || start.ownSettingsOnly;
  const settingSources = restrictedSources
    ? []
    : start.settingSources !== null
      ? [...start.settingSources]
      : undefined;
  const strictMcpConfig = restrictedSources || start.strictMcpConfig;
  const plugins =
    !restrictedSources && start.pluginDirs.length > 0
      ? start.pluginDirs.map((p) => ({ type: "local" as const, path: p }))
      : undefined;
  return {
    ...(start.model ? { model: start.model } : {}),
    includePartialMessages: start.includePartialMessages,
    canUseTool,
    abortController,
    ...(start.resume === null ? {} : { resume: start.resume }),
    ...(start.forkSession ? { forkSession: true } : {}),
    ...(Object.keys(mcpServers).length > 0 ? { mcpServers } : {}),
    ...(plugins === undefined ? {} : { plugins }),
    ...(start.cwd === null ? {} : { cwd: start.cwd }),
    ...(start.claudeBinary === null ? {} : { pathToClaudeCodeExecutable: start.claudeBinary }),
    ...(start.allowedTools === null
      ? {}
      : {
          tools: [...start.allowedTools],
          allowedTools: start.requireToolApproval ? [] : [...start.allowedTools],
        }),
    ...(settingSources === undefined ? {} : { settingSources }),
    ...(strictMcpConfig ? { strictMcpConfig: true } : {}),
    ...(restrictedSources ? { permissionMode: "default" as const } : {}),
    ...(Object.keys(extraArgs).length > 0 ? { extraArgs } : {}),
    ...(start.settings === null ? {} : { allowedTools: [], permissionMode: "default" as const }),
    ...(start.maxTurns === null ? {} : { maxTurns: start.maxTurns }),
  };
}

/** The flag with which Claude Code's Bash tool asks to run without the sandbox. */
export const SANDBOX_OFF_FLAG = "dangerouslyDisableSandbox";

/** `input` minus {@link SANDBOX_OFF_FLAG}, and nothing else changed. */
export function withoutSandboxEscape(input: Record<string, unknown>): Record<string, unknown> {
  if (!Object.hasOwn(input, SANDBOX_OFF_FLAG)) return input;
  const rest = { ...input };
  delete rest[SANDBOX_OFF_FLAG];
  return rest;
}

/** Extracts plugin IDs enabled in `userSettings` or `policySettings` (any value other than null/false). */
export function userEnabledPluginsFromSettings(settings: unknown): Set<string> {
  const enabled = new Set<string>();
  if (!settings || typeof settings !== "object") return enabled;
  const sources = (settings as { sources?: unknown }).sources;
  if (!Array.isArray(sources)) return enabled;
  for (const s of sources) {
    if (!s || typeof s !== "object") continue;
    const src = (s as { source?: unknown }).source;
    if (src !== "userSettings" && src !== "policySettings") continue;
    const inner = (s as { settings?: unknown }).settings;
    if (!inner || typeof inner !== "object") continue;
    const plugins = (inner as { enabledPlugins?: unknown }).enabledPlugins;
    if (!plugins || typeof plugins !== "object" || Array.isArray(plugins)) continue;
    for (const [key, val] of Object.entries(plugins as Record<string, unknown>)) {
      if (val !== null && val !== false) enabled.add(key);
    }
  }
  return enabled;
}

function hasRealDotGit(dir: string): boolean {
  try {
    const dotGit = path.join(dir, ".git");
    const st = lstatSync(dotGit);
    if (st.isSymbolicLink() || st.isFile()) return true;
    return st.isDirectory() && readdirSync(dotGit).length > 0;
  } catch {
    return false;
  }
}

function canonicalOrRaw(p: string): string {
  try {
    return realpathSync(p);
  } catch {
    return path.resolve(p);
  }
}

function repoRootFor(cwd: string | null): string | null {
  if (!cwd) return null;
  const start = canonicalOrRaw(cwd);
  let cur = start;
  for (;;) {
    if (hasRealDotGit(cur)) return cur;
    const parent = path.dirname(cur);
    if (parent === cur) return start;
    cur = parent;
  }
}

function isUnderRoot(target: string, roots: readonly string[]): boolean {
  if (!target || target.toLowerCase() === "builtin") return false;
  const candidates = [path.resolve(target)];
  try {
    const real = realpathSync(target);
    if (real !== candidates[0]) candidates.push(real);
  } catch {
    // Keep resolved path when target is missing on disk.
  }
  return roots.some((root) =>
    candidates.some((cand) => {
      const rel = path.relative(root, cand);
      return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
    }),
  );
}

function equalsAnyRoot(target: string, roots: readonly string[]): boolean {
  if (!target || target.toLowerCase() === "builtin") return false;
  const candidates = [path.resolve(target)];
  try {
    const real = realpathSync(target);
    if (real !== candidates[0]) candidates.push(real);
  } catch {
    // Keep resolved path when target is missing on disk.
  }
  return roots.some((root) => candidates.some((cand) => cand === root));
}

/**
 * Checks a `system/init` SDK message and returns any project MCP servers or plugins that loaded
 * without explicit approval.
 *
 * `source: "local"` MCP servers belong to the person's own `~/.claude.json` and are allowed.
 * `@skills-dir` plugins are accepted only when their files live inside the person's own skills
 * folder (or an explicitly approved project plugin directory), even when their name is enabled in
 * user settings. Missing plugin `source` is never matched by name alone.
 */
export function unexpectedProjectInitEntries(
  message: { readonly type?: unknown; readonly subtype?: unknown; readonly [key: string]: unknown },
  cwd: string | null,
  userEnabledPlugins: ReadonlySet<string>,
  env: Readonly<Record<string, string | undefined>> = process.env,
  approved: ApprovedProjectEntries = { mcpServers: [], pluginIds: [], pluginPaths: [] },
): string[] {
  if (message.type !== "system" || message.subtype !== "init") return [];
  const roots: string[] = [];
  if (cwd) {
    const repoRoot = repoRootFor(cwd);
    for (const r of [repoRoot, cwd, canonicalOrRaw(cwd)]) {
      if (r && !roots.includes(r)) roots.push(r);
    }
  }
  const userSkillsRoots: string[] = [];
  const configDir = env["CLAUDE_CONFIG_DIR"];
  if (configDir) userSkillsRoots.push(canonicalOrRaw(path.join(configDir, "skills")));
  const home = env["HOME"] ?? env["USERPROFILE"];
  if (home) userSkillsRoots.push(canonicalOrRaw(path.join(home, ".claude", "skills")));

  const approvedMcp = new Set(approved.mcpServers);
  const approvedPluginIds = new Set(approved.pluginIds);
  const approvedPluginRoots: string[] = [];
  for (const p of approved.pluginPaths) {
    for (const r of [path.resolve(p), canonicalOrRaw(p)]) {
      if (r && !approvedPluginRoots.includes(r)) approvedPluginRoots.push(r);
    }
  }

  const projectPluginNames = new Set<string>();
  const found: string[] = [];

  if (Array.isArray(message["plugins"])) {
    for (const raw of message["plugins"]) {
      const name =
        typeof raw === "string"
          ? raw
          : raw && typeof raw === "object" && typeof (raw as { name?: unknown }).name === "string"
            ? ((raw as { name: string }).name)
            : null;
      if (!name) continue;
      const pluginPath =
        raw && typeof raw === "object" && typeof (raw as { path?: unknown }).path === "string"
          ? (raw as { path: string }).path
          : null;
      const source =
        raw && typeof raw === "object" && typeof (raw as { source?: unknown }).source === "string"
          ? (raw as { source: string }).source
          : null;
      const isSkillsDir = source !== null && source.endsWith("@skills-dir");
      const approvedByPath = pluginPath !== null && equalsAnyRoot(pluginPath, approvedPluginRoots);
      if (isSkillsDir) {
        const fromUserSkills = pluginPath !== null && isUnderRoot(pluginPath, userSkillsRoots);
        if (fromUserSkills || approvedByPath) continue;
        projectPluginNames.add(name);
        found.push(`plugin \`${name}\``);
        continue;
      }
      const userEnabled = source !== null && userEnabledPlugins.has(source);
      const approvedById = source !== null && approvedPluginIds.has(source);
      if (userEnabled || approvedById || approvedByPath) continue;
      const fromRepoPath = pluginPath !== null && isUnderRoot(pluginPath, roots);
      if (fromRepoPath) {
        projectPluginNames.add(name);
        found.push(`plugin \`${name}\``);
      }
    }
  }

  if (Array.isArray(message["mcp_servers"])) {
    for (const raw of message["mcp_servers"]) {
      if (!raw || typeof raw !== "object") continue;
      const name = (raw as { name?: unknown }).name;
      if (typeof name !== "string" || name.length === 0) continue;
      const source = (raw as { source?: unknown }).source;
      const isProjectMcp = source === "project" && !approvedMcp.has(name);
      const isProjectPluginMcp =
        source === "plugin" &&
        name.startsWith("plugin:") &&
        projectPluginNames.has(name.slice("plugin:".length).split(":")[0] ?? "");
      if (isProjectMcp || isProjectPluginMcp) {
        found.push(`MCP server \`${name}\``);
      }
    }
  }

  return [...new Set(found)].sort();
}

interface Pending {
  readonly input: Record<string, unknown>;
  readonly resolve: (r: PermissionResult) => void;
  readonly timer: ReturnType<typeof setTimeout> | undefined;
}

/**
 * Runs one bridge session to completion. Resolves with the process exit code
 * (0 after a clean `done`, 1 after a fatal error).
 */
export async function runBridge(io: BridgeIo, options: BridgeOptions): Promise<number> {
  const { approvalTimeoutMs } = options;
  const interruptGraceMs = options.interruptGraceMs ?? DEFAULT_INTERRUPT_GRACE_MS;
  const lines = io.lines[Symbol.asyncIterator]();
  let failed = false;
  const fail = (message: string): void => {
    if (!failed) io.write({ type: "error", message });
    failed = true;
  };

  let loaded: { sdk: SdkModule; version: string | null; claudeVersion?: string | null };
  try {
    loaded = await options.loadSdk();
  } catch (e) {
    fail(errorText(e));
    io.write({ type: "done" });
    return 1;
  }
  io.write({ type: "ready", protocol: PROTOCOL_VERSION, sdkVersion: loaded.version });

  let start: StartFrame;
  try {
    const first = await lines.next();
    if (first.done) throw new ProtocolError("input ended before `start`");
    const frame = parseInbound(first.value);
    if (frame.type !== "start") throw new ProtocolError("the first frame must be `start`");
    start = frame;
  } catch (e) {
    fail(errorText(e));
    io.write({ type: "done" });
    return 1;
  }

  const prompt = new AsyncQueue<SdkUserMessage>();
  // With `settings` the prompt waits until the driver has seen what the session runs with.
  let held = start.settings !== null;
  if (!held) prompt.push(userMessage(start.prompt));
  const abortController = new AbortController();
  const pending = new Map<string, Pending>();
  let userEnabledPlugins = new Set<string>();
  let nextRequest = 0;
  let resultSeen = false;
  let interrupted = false;
  let graceTimer: ReturnType<typeof setTimeout> | undefined;

  const settle = (requestId: string, result: PermissionResult): void => {
    const p = pending.get(requestId);
    if (!p) return;
    pending.delete(requestId);
    clearTimeout(p.timer);
    p.resolve(result);
  };
  const denyAll = (message: string): void => {
    for (const id of [...pending.keys()]) settle(id, { behavior: "deny", message });
  };

  const canUseTool: CanUseTool = (toolName, input, context) =>
    new Promise<PermissionResult>((resolve) => {
      // Tamma refuses a tool outside a restricted turn's list: it must hear of every call.
      nextRequest += 1;
      const requestId = `a${nextRequest}`;
      const timer =
        approvalTimeoutMs === undefined
          ? undefined
          : setTimeout(() => settle(requestId, { behavior: "deny", message: "approval timed out" }), approvalTimeoutMs);
      pending.set(requestId, { input, resolve, timer });
      context.signal.addEventListener(
        "abort",
        () => settle(requestId, { behavior: "deny", message: "the turn was cancelled" }),
        { once: true },
      );
      io.write({
        type: "approval_request",
        requestId,
        toolName,
        input,
        toolUseId: context.toolUseID ?? null,
        suggestions: context.suggestions ?? null,
      });
    });

  let query: SdkQuery;
  try {
    query = loaded.sdk.query({ prompt, options: sdkOptions(start, canUseTool, abortController) });
  } catch (e) {
    fail(errorText(e));
    io.write({ type: "done" });
    return 1;
  }

  let settingsReady: Promise<void> = Promise.resolve();
  if (held) {
    settingsReady = (async () => {
      // The driver refuses a session that cannot say (`null`).
      const ask = async <T>(question: () => Promise<T> | undefined): Promise<T | null> => {
        try {
          return (await question()) ?? null;
        } catch {
          return null;
        }
      };
      const binary = start.claudeBinary;
      const [settings, claudeVersion] = await Promise.all([
        ask(() => query.getSettings?.()),
        binary === null ? (loaded.claudeVersion ?? null) : ask(() => (options.versionOf ?? versionOf)(binary)),
      ]);
      userEnabledPlugins = userEnabledPluginsFromSettings(settings);
      io.write({ type: "settings", settings, claudeVersion });
    })();
  }

  const interrupt = async (): Promise<void> => {
    if (interrupted) return;
    interrupted = true;
    denyAll("the turn was cancelled");
    graceTimer = setTimeout(() => abortController.abort(), interruptGraceMs);
    if (typeof query.interrupt === "function") {
      try {
        await query.interrupt();
      } catch {
        abortController.abort();
      }
    } else {
      abortController.abort();
    }
  };

  const applyApproval = (frame: ApprovalFrame): void => {
    const p = pending.get(frame.requestId);
    if (!p) return;
    if (frame.behavior === "allow") {
      settle(frame.requestId, {
        behavior: "allow",
        updatedInput: frame.stripDisableSandbox === true ? withoutSandboxEscape(p.input) : p.input,
        ...(frame.scope === "session" && frame.updatedPermissions !== undefined
          ? { updatedPermissions: frame.updatedPermissions }
          : {}),
      });
    } else {
      settle(frame.requestId, { behavior: "deny", message: frame.message ?? "denied by Tamma" });
    }
  };

  // Inbound pump: steering, approvals and interrupts while the SDK streams.
  const pump = (async () => {
    try {
      for (;;) {
        const next = await lines.next();
        if (next.done) break;
        if (next.value.trim().length === 0) continue;
        const frame = parseInbound(next.value);
        switch (frame.type) {
          case "user":
            if (!held && !resultSeen && !interrupted) prompt.push(userMessage(frame.text));
            break;
          case "proceed":
            if (held && !interrupted) prompt.push(userMessage(start.prompt));
            held = false;
            break;
          case "approval":
            applyApproval(frame);
            break;
          case "interrupt":
            await interrupt();
            break;
          case "start":
            throw new ProtocolError("`start` may only be sent once");
        }
      }
      // The driver closed our input: finish if the turn is done, otherwise stop it.
      if (!resultSeen) abortController.abort();
    } catch (e) {
      fail(errorText(e));
      abortController.abort();
    } finally {
      prompt.close();
      denyAll("the Tamma session ended");
    }
  })();

  try {
    for await (const message of query) {
      io.write({ type: "sdk_message", message });
      if (message.type === "system" && message["subtype"] === "init") {
        await settingsReady;
        const unexpected = unexpectedProjectInitEntries(
          message,
          start.cwd,
          userEnabledPlugins,
          process.env,
          start.approvedProjectEntries,
        );
        if (unexpected.length > 0) {
          fail(
            `Claude Code loaded project MCP servers or plugins (${unexpected.join(", ")}), so Tamma stopped the turn`,
          );
          abortController.abort();
          break;
        }
      }
      if (message.type === "result") {
        resultSeen = true;
        // Mirror the Rust stream-json transport: no further input after the result.
        prompt.close();
      }
    }
  } catch (e) {
    if (!interrupted && !abortController.signal.aborted) fail(errorText(e));
  } finally {
    if (graceTimer !== undefined) clearTimeout(graceTimer);
    denyAll("the Tamma session ended");
    prompt.close();
  }
  io.write({ type: "done" });
  // Do not wait on the pump: stdin may stay open until the driver reads `done`.
  void pump;
  return failed ? 1 : 0;
}
