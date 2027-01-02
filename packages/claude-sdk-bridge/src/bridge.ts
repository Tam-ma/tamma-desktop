import {
  type ApprovalFrame,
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
      { type: "stdio" as const, command: s.command, args: [...s.args], env: { ...s.env }, ...(s.timeout === undefined ? {} : { timeout: s.timeout }) },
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
  return {
    ...(start.model ? { model: start.model } : {}),
    includePartialMessages: start.includePartialMessages,
    canUseTool,
    abortController,
    ...(start.resume === null ? {} : { resume: start.resume }),
    ...(start.forkSession ? { forkSession: true } : {}),
    ...(Object.keys(mcpServers).length > 0 ? { mcpServers } : {}),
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

  if (held) {
    void (async () => {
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
