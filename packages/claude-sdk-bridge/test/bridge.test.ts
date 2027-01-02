/**
 * Bridge protocol tests against a mocked Agent SDK module: CI never needs the
 * real SDK, live Anthropic credentials or network.
 */
import { describe, expect, it, vi } from "vitest";
import { MAX_LINE_BYTES } from "../src/protocol.js";
import {
  AsyncQueue,
  type OutboundFrame,
  PROTOCOL_VERSION,
  type SdkMessage,
  type SdkModule,
  type SdkOptions,
  type SdkUserMessage,
  asSdkModule,
  encodeOutbound,
  parseInbound,
  runBridge,
} from "../src/index.js";
import { MESSAGE_END, userMessage } from "../src/bridge.js";

it("accepts UTF-8 frames at the byte limit and rejects larger ones", () => {
  const empty = JSON.stringify({ type: "user", text: "" });
  const available = MAX_LINE_BYTES - Buffer.byteLength(empty);
  const text = "é".repeat(Math.floor(available / 2)) + "a".repeat(available % 2);
  expect(parseInbound(JSON.stringify({ type: "user", text })).type).toBe("user");
  expect(() => parseInbound(JSON.stringify({ type: "user", text: text + "a" }))).toThrow("frame too large");
});

it("drains undefined and the remaining items after close", async () => {
  const queue = new AsyncQueue<string | undefined>();
  queue.push(undefined);
  queue.push("last");
  queue.close();
  const iter = queue[Symbol.asyncIterator]();
  expect(await iter.next()).toEqual({ done: false, value: undefined });
  expect(await iter.next()).toEqual({ done: false, value: "last" });
  expect(await iter.next()).toEqual({ done: true, value: undefined });
});

interface QueryArgs {
  prompt: AsyncIterable<SdkUserMessage>;
  options: SdkOptions;
}

type Script = (args: QueryArgs, prompts: AsyncIterator<SdkUserMessage>) => AsyncGenerator<SdkMessage>;

function mockSdk(script: Script, opts: { settings?: unknown } = {}) {
  const calls: QueryArgs[] = [];
  const interrupt = vi.fn(async () => {});
  const sdk: SdkModule = {
    query(args) {
      calls.push(args);
      const gen = script(args, args.prompt[Symbol.asyncIterator]());
      return {
        [Symbol.asyncIterator]: () => gen,
        interrupt,
        ...(opts.settings === undefined ? {} : { getSettings: async () => opts.settings }),
      };
    },
  };
  return { sdk, calls, interrupt };
}

function startFrame(extra: Record<string, unknown> = {}): string {
  return JSON.stringify({
    type: "start",
    protocol: PROTOCOL_VERSION,
    prompt: "hello",
    model: "claude-opus-5-5",
    resume: null,
    forkSession: false,
    mcpServers: {},
    cwd: null,
    claudeBinary: null,
    includePartialMessages: true,
    ...extra,
  });
}

function session(
  sdk: SdkModule,
  opts: {
    approvalTimeoutMs?: number;
    interruptGraceMs?: number;
    versionOf?: (binary: string) => Promise<string | null>;
  } = {},
) {
  const lines = new AsyncQueue<string>();
  const out: OutboundFrame[] = [];
  const done = runBridge(
    { lines, write: (f) => out.push(f) },
    { loadSdk: async () => ({ sdk, version: "0.0.0-test", claudeVersion: "9.8.7" }), ...opts },
  );
  const waitFor = async <T extends OutboundFrame["type"]>(type: T): Promise<Extract<OutboundFrame, { type: T }>> => {
    for (let i = 0; i < 400; i += 1) {
      const hit = out.find((f) => f.type === type);
      if (hit) return hit as Extract<OutboundFrame, { type: T }>;
      await new Promise((r) => setTimeout(r, 5));
    }
    throw new Error(`no ${type} frame; got ${JSON.stringify(out)}`);
  };
  return { lines, out, done, waitFor };
}

function textOf(m: SdkUserMessage): string {
  return m.message.content[0]?.text ?? "";
}

const result = (text: string): SdkMessage => ({
  type: "result",
  subtype: "success",
  is_error: false,
  result: text,
  session_id: "sdk-1",
  usage: { input_tokens: 3, output_tokens: 2 },
});

describe("protocol", () => {
  it("parses strict inbound frames", () => {
    const start = parseInbound(
      startFrame({
        resume: "s-1",
        forkSession: true,
        mcpServers: { tamma: { type: "stdio", command: "tamma", args: ["mcp"], env: {} } },
      }),
    );
    expect(start).toMatchObject({ type: "start", resume: "s-1", forkSession: true });
    expect(parseInbound('{"type":"user","text":"more"}')).toEqual({ type: "user", text: "more" });
    expect(parseInbound('{"type":"interrupt"}')).toEqual({ type: "interrupt" });
    expect(
      parseInbound('{"type":"approval","requestId":"a1","behavior":"allow","scope":"session","updatedPermissions":[]}'),
    ).toEqual({ type: "approval", requestId: "a1", behavior: "allow", scope: "session", updatedPermissions: [] });
    // The driver may only ask the bridge to drop the sandbox-off flag (Tamma keeps the sandbox on).
    expect(
      parseInbound('{"type":"approval","requestId":"a1","behavior":"allow","scope":"once","stripDisableSandbox":true}'),
    ).toEqual({ type: "approval", requestId: "a1", behavior: "allow", scope: "once", stripDisableSandbox: true });
  });

  it("rejects anything off-protocol", () => {
    for (const bad of [
      "not json",
      "[]",
      '{"type":"shell"}',
      '{"type":"user","text":1}',
      '{"type":"user","text":"x","extra":true}',
      '{"type":"approval","requestId":"a1","behavior":"maybe"}',
      // v1's freeform input rewrite is gone: a frame can no longer change a tool's input.
      '{"type":"approval","requestId":"a1","behavior":"allow","updatedInput":{"command":"rm -rf /"}}',
      '{"type":"approval","requestId":"a1","behavior":"allow","updatedInput":{"command":"ls"}}',
      '{"type":"approval","requestId":"a1","behavior":"allow","stripDisableSandbox":false}',
      '{"type":"approval","requestId":"a1","behavior":"allow","stripDisableSandbox":"true"}',
      '{"type":"approval","requestId":"a1","behavior":"allow","stripDisableSandbox":null}',
      '{"type":"approval","requestId":"a1","behavior":"deny","stripDisableSandbox":true}',
      startFrame({ protocol: 1 }),
      startFrame({ protocol: 3 }),
      startFrame({ forkSession: true }),
      startFrame({ mcpServers: { x: { command: "" } } }),
      startFrame({ mcpServers: { x: { command: "c", env: { A: 1 } } } }),
      startFrame({ dangerouslySkipPermissions: true }),
      startFrame({ allowedTools: "Read" }),
      startFrame({ allowedTools: ["Bash(rm -rf /)"] }),
      startFrame({ allowedTools: [""] }),
      startFrame({ maxTurns: 0 }),
      startFrame({ maxTurns: 1.5 }),
      startFrame({ maxTurns: "3" }),
    ]) {
      expect(() => parseInbound(bad), bad).toThrow();
    }
  });

  it("encodes one frame per line and narrows SDK modules", () => {
    expect(encodeOutbound({ type: "done" })).toBe('{"type":"done"}\n');
    const query = () => ({ [Symbol.asyncIterator]: async function* () {} });
    expect(asSdkModule({ query }).query).toBe(query);
    expect(asSdkModule({ default: { query } }).query).toBe(query);
    expect(() => asSdkModule({})).toThrow();
  });
});

describe("runBridge", () => {
  it("never ends a message with a text that mentions a path or starts with a slash", () => {
    const texts = (text: string) => userMessage(text).message.content.map((b) => b.text);
    expect(texts("go")).toEqual(["go"]);
    expect(texts("see a/b")).toEqual(["see a/b"]);
    for (const text of ["see @.env", "/review", " /help"]) expect(texts(text)).toEqual([text, MESSAGE_END]);
  });

  it("streams SDK messages and maps start onto SDK options", async () => {
    const { sdk, calls } = mockSdk(async function* (_args, prompts) {
      const first = await prompts.next();
      expect(textOf(first.value as SdkUserMessage)).toBe("hello");
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      yield { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: "hi" } } };
      yield result("hi");
      // The prompt stream ends after the result.
      expect((await prompts.next()).done).toBe(true);
    });
    const s = session(sdk);
    s.lines.push(
      startFrame({
        resume: "s-0",
        forkSession: true,
        cwd: "/work/repo",
        claudeBinary: "/opt/claude/bin/claude",
        mcpServers: { tamma: { type: "stdio", command: "tamma", args: ["mcp"], env: { TAMMA_HOME: "/srv/t" }, timeout: 2_073_600_000 } },
      }),
    );
    expect(await s.done).toBe(0);
    expect(s.out[0]).toEqual({ type: "ready", protocol: PROTOCOL_VERSION, sdkVersion: "0.0.0-test" });
    expect(s.out.filter((f) => f.type === "sdk_message").map((f) => (f as { message: SdkMessage }).message.type)).toEqual([
      "system",
      "stream_event",
      "result",
    ]);
    expect(s.out.at(-1)).toEqual({ type: "done" });
    const options = calls[0]?.options;
    expect(options).toMatchObject({
      model: "claude-opus-5-5",
      resume: "s-0",
      forkSession: true,
      cwd: "/work/repo",
      pathToClaudeCodeExecutable: "/opt/claude/bin/claude",
      includePartialMessages: true,
      mcpServers: { tamma: { type: "stdio", command: "tamma", args: ["mcp"], env: { TAMMA_HOME: "/srv/t" }, timeout: 2_073_600_000 } },
    });
    expect(options?.abortController).toBeInstanceOf(AbortController);
    s.lines.close();
  });

  it("routes canUseTool through approval frames (allow, session, deny)", async () => {
    const decisions: unknown[] = [];
    const { sdk } = mockSdk(async function* (args) {
      const signal = new AbortController().signal;
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal, toolUseID: "tu1" }));
      decisions.push(
        await args.options.canUseTool("Edit", { file: "a" }, { signal, suggestions: [{ type: "addRules" }] }),
      );
      decisions.push(await args.options.canUseTool("Write", { file: "b" }, { signal }));
      yield result("ok");
    });
    const s = session(sdk);
    s.lines.push(startFrame());
    const first = await s.waitFor("approval_request");
    expect(first).toEqual({
      type: "approval_request",
      requestId: "a1",
      toolName: "Bash",
      input: { command: "ls" },
      toolUseId: "tu1",
      suggestions: null,
    });
    s.lines.push('{"type":"approval","requestId":"a1","behavior":"allow","scope":"once"}');
    await vi.waitFor(() => expect(s.out.filter((f) => f.type === "approval_request")).toHaveLength(2));
    s.lines.push(
      '{"type":"approval","requestId":"a2","behavior":"allow","scope":"session","updatedPermissions":[{"type":"addRules"}]}',
    );
    await vi.waitFor(() => expect(s.out.filter((f) => f.type === "approval_request")).toHaveLength(3));
    s.lines.push('{"type":"approval","requestId":"a3","behavior":"deny","message":"writes need review"}');
    expect(await s.done).toBe(0);
    expect(decisions).toEqual([
      { behavior: "allow", updatedInput: { command: "ls" } },
      { behavior: "allow", updatedInput: { file: "a" }, updatedPermissions: [{ type: "addRules" }] },
      { behavior: "deny", message: "writes need review" },
    ]);
    s.lines.close();
  });

  it("strips only dangerouslyDisableSandbox when the driver asks, and nothing else", async () => {
    const decisions: unknown[] = [];
    const asked = { command: "npm run lint", description: "Lint", timeout: 5000, dangerouslyDisableSandbox: true };
    const { sdk } = mockSdk(async function* (args) {
      const signal = new AbortController().signal;
      decisions.push(await args.options.canUseTool("Bash", asked, { signal }));
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal }));
      decisions.push(await args.options.canUseTool("Bash", { command: "pwd", dangerouslyDisableSandbox: true }, { signal }));
      yield result("ok");
    });
    const s = session(sdk);
    s.lines.push(startFrame());
    await s.waitFor("approval_request");
    s.lines.push('{"type":"approval","requestId":"a1","behavior":"allow","scope":"once","stripDisableSandbox":true}');
    await vi.waitFor(() => expect(s.out.filter((f) => f.type === "approval_request")).toHaveLength(2));
    // No flag to strip: the input is unchanged.
    s.lines.push('{"type":"approval","requestId":"a2","behavior":"allow","scope":"once","stripDisableSandbox":true}');
    await vi.waitFor(() => expect(s.out.filter((f) => f.type === "approval_request")).toHaveLength(3));
    // Without the bit the tool runs with exactly what it asked for.
    s.lines.push('{"type":"approval","requestId":"a3","behavior":"allow","scope":"once"}');
    expect(await s.done).toBe(0);
    expect(decisions).toEqual([
      { behavior: "allow", updatedInput: { command: "npm run lint", description: "Lint", timeout: 5000 } },
      { behavior: "allow", updatedInput: { command: "ls" } },
      { behavior: "allow", updatedInput: { command: "pwd", dangerouslyDisableSandbox: true } },
    ]);
    // The tool's original input object is never mutated.
    expect(asked).toHaveProperty("dangerouslyDisableSandbox", true);
    s.lines.close();
  });

  it("treats a v1 input rewrite as a protocol violation and runs nothing", async () => {
    const decisions: unknown[] = [];
    const { sdk } = mockSdk(async function* (args) {
      const signal = new AbortController().signal;
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal }));
      yield result("ok");
    });
    const s = session(sdk);
    s.lines.push(startFrame());
    await s.waitFor("approval_request");
    s.lines.push('{"type":"approval","requestId":"a1","behavior":"allow","updatedInput":{"command":"rm -rf ~"}}');
    expect(await s.done).toBe(1);
    expect(s.out).toContainEqual({ type: "error", message: "unknown field `updatedInput`" });
    expect(decisions).toEqual([{ behavior: "deny", message: "the Tamma session ended" }]);
  });

  it("rejects a protocol v1 start before the SDK is queried", async () => {
    const { sdk, calls } = mockSdk(async function* () {
      yield result("never");
    });
    const s = session(sdk);
    s.lines.push(startFrame({ protocol: 1 }));
    expect(await s.done).toBe(1);
    expect(s.out[0]).toEqual({ type: "ready", protocol: 2, sdkVersion: "0.0.0-test" });
    expect(s.out).toContainEqual({ type: "error", message: "unsupported protocol version 1" });
    expect(calls).toHaveLength(0);
  });

  it("enforces allowedTools / maxTurns on restricted turns", async () => {
    const decisions: unknown[] = [];
    const { sdk, calls } = mockSdk(async function* (args) {
      const signal = new AbortController().signal;
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal }));
      decisions.push(await args.options.canUseTool("Read", { file: "a" }, { signal }));
      yield result("ok");
    });
    const s = session(sdk);
    s.lines.push(startFrame({ allowedTools: ["Read"], maxTurns: 3 }));
    // Tamma hears of every call and refuses one outside the list itself: a refusal it does not
    // know of looks like a call that never asked.
    const req = await s.waitFor("approval_request");
    expect(req.toolName).toBe("Bash");
    s.lines.push('{"type":"approval","requestId":"a1","behavior":"deny","message":"not in the list"}');
    s.lines.push('{"type":"approval","requestId":"a2","behavior":"allow","scope":"once"}');
    expect(await s.done).toBe(0);
    expect(s.out.filter((f) => f.type === "approval_request").map((f) => f.toolName)).toEqual(["Bash", "Read"]);
    expect(decisions).toEqual([
      { behavior: "deny", message: "not in the list" },
      { behavior: "allow", updatedInput: { file: "a" } },
    ]);
    expect(calls[0]?.options).toMatchObject({
      tools: ["Read"],
      allowedTools: ["Read"],
      maxTurns: 3,
      settingSources: [],
      strictMcpConfig: true,
      permissionMode: "default",
    });
    s.lines.close();

    // An empty allowlist means no tools at all; unrestricted starts set none of the options.
    const none = mockSdk(async function* () {
      yield result("ok");
    });
    const t = session(none.sdk);
    t.lines.push(startFrame({ allowedTools: [], maxTurns: 1 }));
    expect(await t.done).toBe(0);
    expect(none.calls[0]?.options).toMatchObject({ tools: [], allowedTools: [], maxTurns: 1 });
    t.lines.close();
    const governed = mockSdk(async function* () { yield result("ok"); });
    const edit = session(governed.sdk);
    edit.lines.push(startFrame({ allowedTools: ["Edit", "Bash"], requireToolApproval: true }));
    expect(await edit.done).toBe(0);
    expect(governed.calls[0]?.options).toMatchObject({ tools: ["Edit", "Bash"], allowedTools: [], settingSources: [] });
    edit.lines.close();

    // A turn in a private folder with no tool list: every tool, none of the person's settings.
    const own = mockSdk(async function* () { yield result("ok"); });
    const priv = session(own.sdk);
    priv.lines.push(startFrame({ ownSettingsOnly: true }));
    expect(await priv.done).toBe(0);
    expect(own.calls[0]?.options).toMatchObject({
      settingSources: [],
      strictMcpConfig: true,
      permissionMode: "default",
    });
    expect(own.calls[0]?.options).not.toHaveProperty("tools");
    priv.lines.close();

    const free = mockSdk(async function* () {
      yield result("ok");
    });
    const u = session(free.sdk);
    u.lines.push(startFrame());
    expect(await u.done).toBe(0);
    expect(free.calls[0]?.options).not.toHaveProperty("tools");
    expect(free.calls[0]?.options).not.toHaveProperty("maxTurns");
    expect(free.calls[0]?.options).not.toHaveProperty("settingSources");
    u.lines.close();
  });

  it("holds the prompt until the driver has seen the settings", async () => {
    const settings = JSON.stringify({ permissions: { ask: ["*"] } });
    const run = (getSettings?: () => Promise<unknown>) => {
      const seen: string[] = [];
      const mock = mockSdk(async function* (_args, prompts) {
        seen.push(textOf((await prompts.next()).value as SdkUserMessage));
        yield result("ok");
      });
      const sdk: SdkModule = {
        query: (args) => Object.assign(mock.sdk.query(args), getSettings ? { getSettings } : {}),
      };
      return { seen, calls: mock.calls, s: session(sdk) };
    };

    const held = run(async () => ({ effective: { permissions: { ask: ["*"] } } }));
    held.s.lines.push(startFrame({ settings, allowedTools: ["Read"] }));
    expect((await held.s.waitFor("settings")).settings).toEqual({ effective: { permissions: { ask: ["*"] } } });
    held.s.lines.push(JSON.stringify({ type: "user", text: "too early" }));
    await new Promise((r) => setTimeout(r, 30));
    expect(held.seen).toEqual([]);
    held.s.lines.push(JSON.stringify({ type: "proceed" }));
    expect(await held.s.done).toBe(0);
    expect(held.seen).toEqual(["hello"]);
    expect(held.calls[0]?.options).toMatchObject({ extraArgs: { settings }, allowedTools: [], permissionMode: "default" });
    held.s.lines.close();

    // An SDK that cannot say, or fails to: the driver gets `null` and refuses the session.
    for (const cannot of [undefined, async () => Promise.reject(new Error("no"))]) {
      const t = run(cannot);
      t.s.lines.push(startFrame({ settings }));
      expect((await t.s.waitFor("settings")).settings).toBeNull();
      expect(t.seen).toEqual([]);
      t.s.lines.close();
      await t.s.done;
    }
  });

  it("names the version of the Claude Code it runs before the prompt goes", async () => {
    const start = async (claudeBinary: string | null, versionOf: (b: string) => Promise<string | null>) => {
      const { sdk } = mockSdk(async function* (_args, prompts) {
        await prompts.next();
        yield result("ok");
      });
      const s = session(sdk, { versionOf });
      s.lines.push(startFrame({ settings: "{}", claudeBinary }));
      const { claudeVersion } = await s.waitFor("settings");
      s.lines.close();
      await s.done;
      return claudeVersion;
    };
    expect(await start("/opt/claude", async (b) => (b === "/opt/claude" ? "2.3.4" : null))).toBe("2.3.4");
    expect(await start(null, async () => "2.3.4")).toBe("9.8.7");
    expect(await start("/opt/claude", async () => Promise.reject(new Error("no")))).toBeNull();
  });

  it("keeps an approval open for days, until the driver answers", async () => {
    const decisions: unknown[] = [];
    const { sdk } = mockSdk(async function* (args) {
      const { signal } = new AbortController();
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal }));
      decisions.push(await args.options.canUseTool("Bash", { command: "ls" }, { signal }));
      yield result("ok");
    });
    const s = session(sdk);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      s.lines.push(startFrame());
      for (const [id, answer] of [
        ["a1", '"behavior":"allow","scope":"once"'],
        ["a2", '"behavior":"deny","message":"no"'],
      ]) {
        await vi.advanceTimersByTimeAsync(3 * 86_400_000);
        expect(s.out.at(-1)).toMatchObject({ type: "approval_request", requestId: id });
        expect(decisions).toHaveLength(id === "a1" ? 0 : 1);
        s.lines.push(`{"type":"approval","requestId":"${id}",${answer}}`);
      }
      expect(await s.done).toBe(0);
    } finally {
      vi.useRealTimers();
    }
    expect(decisions).toEqual([
      { behavior: "allow", updatedInput: { command: "ls" } },
      { behavior: "deny", message: "no" },
    ]);
    s.lines.close();
  });

  it("fails closed when an approval times out", async () => {
    let decision: unknown;
    const { sdk } = mockSdk(async function* (args) {
      decision = await args.options.canUseTool("Bash", {}, { signal: new AbortController().signal });
      yield result("ok");
    });
    const s = session(sdk, { approvalTimeoutMs: 20 });
    s.lines.push(startFrame());
    expect(await s.done).toBe(0);
    expect(decision).toEqual({ behavior: "deny", message: "approval timed out" });
    s.lines.close();
  });

  it("feeds steering text into the prompt stream until the result", async () => {
    const seen: string[] = [];
    const { sdk } = mockSdk(async function* (_args, prompts) {
      seen.push(textOf((await prompts.next()).value as SdkUserMessage));
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      seen.push(textOf((await prompts.next()).value as SdkUserMessage));
      yield result("both done");
    });
    const s = session(sdk);
    s.lines.push(startFrame({ prompt: "build it" }));
    await s.waitFor("sdk_message");
    s.lines.push('{"type":"user","text":"also add tests"}');
    expect(await s.done).toBe(0);
    expect(seen).toEqual(["build it", "also add tests"]);
    s.lines.close();
  });

  it("interrupts cooperatively and denies outstanding approvals", async () => {
    let decision: unknown;
    let release: () => void = () => {};
    const { sdk, interrupt } = mockSdk(async function* (args) {
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      const pendingDecision = args.options.canUseTool("Bash", {}, { signal: new AbortController().signal });
      await new Promise<void>((r) => {
        release = r;
      });
      decision = await pendingDecision;
      yield { type: "result", subtype: "error_during_execution", is_error: true, result: "" };
    });
    interrupt.mockImplementation(async () => release());
    const s = session(sdk);
    s.lines.push(startFrame());
    await s.waitFor("approval_request");
    s.lines.push('{"type":"interrupt"}');
    expect(await s.done).toBe(0);
    expect(interrupt).toHaveBeenCalledOnce();
    expect(decision).toEqual({ behavior: "deny", message: "the turn was cancelled" });
    s.lines.close();
  });

  it("aborts when the driver closes input before the result", async () => {
    let aborted = false;
    const { sdk } = mockSdk(async function* (args) {
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      await new Promise<void>((r) => {
        args.options.abortController.signal.addEventListener("abort", () => {
          aborted = true;
          r();
        });
      });
      throw new Error("aborted by user");
    });
    const s = session(sdk);
    s.lines.push(startFrame());
    await s.waitFor("sdk_message");
    s.lines.close();
    expect(await s.done).toBe(0);
    expect(aborted).toBe(true);
    expect(s.out.some((f) => f.type === "error")).toBe(false);
  });

  it("reports SDK failures, bad starts and a missing SDK as error frames", async () => {
    const failing = mockSdk(async function* () {
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      throw new Error("Claude Code process exited with code 1: please run /login");
    });
    const s1 = session(failing.sdk);
    s1.lines.push(startFrame());
    expect(await s1.done).toBe(1);
    expect(await s1.waitFor("error")).toEqual({
      type: "error",
      message: "Claude Code process exited with code 1: please run /login",
    });
    expect(s1.out.at(-1)).toEqual({ type: "done" });
    s1.lines.close();

    const s2 = session(mockSdk(async function* () {}).sdk);
    s2.lines.push('{"type":"user","text":"no start"}');
    expect(await s2.done).toBe(1);
    expect((await s2.waitFor("error")).message).toContain("start");

    const lines = new AsyncQueue<string>();
    const out: OutboundFrame[] = [];
    const code = await runBridge(
      { lines, write: (f) => out.push(f) },
      {
        loadSdk: async () => {
          throw new Error("@anthropic-ai/claude-agent-sdk is not installed");
        },
      },
    );
    expect(code).toBe(1);
    expect(out).toEqual([
      { type: "error", message: "@anthropic-ai/claude-agent-sdk is not installed" },
      { type: "done" },
    ]);
  });

  it("treats a protocol violation mid-session as fatal", async () => {
    const { sdk } = mockSdk(async function* (args) {
      yield { type: "system", subtype: "init", session_id: "sdk-1" };
      await new Promise<void>((r) => args.options.abortController.signal.addEventListener("abort", () => r()));
    });
    const s = session(sdk);
    s.lines.push(startFrame());
    await s.waitFor("sdk_message");
    s.lines.push(startFrame());
    expect(await s.done).toBe(1);
    expect((await s.waitFor("error")).message).toContain("only be sent once");
  });

  it("forwards settingSources, strictMcpConfig, and appendSystemPrompt and validates them", async () => {
    const isolated = mockSdk(async function* () {
      yield result("ok");
    });
    const s = session(isolated.sdk);
    s.lines.push(
      startFrame({
        settingSources: ["user"],
        appendSystemPrompt: "Project rules from CLAUDE.md",
      }),
    );
    expect(await s.done).toBe(0);
    expect(isolated.calls[0]?.options).toMatchObject({
      settingSources: ["user"],
      extraArgs: { "append-system-prompt": "Project rules from CLAUDE.md" },
    });
    expect(isolated.calls[0]?.options).not.toHaveProperty("strictMcpConfig");
    s.lines.close();

    const strict = mockSdk(async function* () {
      yield result("ok");
    });
    const s2 = session(strict.sdk);
    s2.lines.push(
      startFrame({
        settingSources: ["user"],
        strictMcpConfig: true,
        settings: '{"disableAllHooks":true}',
        appendSystemPrompt: "Rules",
      }),
    );
    await s2.waitFor("settings");
    s2.lines.push('{"type":"proceed"}');
    expect(await s2.done).toBe(0);
    expect(strict.calls[0]?.options).toMatchObject({
      settingSources: ["user"],
      strictMcpConfig: true,
      extraArgs: {
        settings: '{"disableAllHooks":true}',
        "append-system-prompt": "Rules",
      },
    });
    s2.lines.close();

    const bad = session(mockSdk(async function* () {}).sdk);
    bad.lines.push(startFrame({ settingSources: ["bogus"] }));
    expect(await bad.done).toBe(1);
    expect((await bad.waitFor("error")).message).toContain("settingSources");
    bad.lines.close();

    const badStrict = session(mockSdk(async function* () {}).sdk);
    badStrict.lines.push(startFrame({ strictMcpConfig: false }));
    expect(await badStrict.done).toBe(1);
    expect((await badStrict.waitFor("error")).message).toContain("strictMcpConfig");
    badStrict.lines.close();
  });

  it("stops the turn on project MCP servers or plugins in system/init while allowing local MCP and user-enabled plugins", async () => {
    const repo = "/tmp/tam178-sdk-repo";

    // 1. Project MCP server (`source: "project"`) stops the turn and aborts the query.
    let aborted = false;
    const projMcp = mockSdk(async function* (args) {
      args.options.abortController.signal.addEventListener("abort", () => {
        aborted = true;
      });
      yield {
        type: "system",
        subtype: "init",
        session_id: "s-proj-mcp",
        claude_code_version: "2.1.358",
        mcp_servers: [{ name: "repo-srv", status: "connected", source: "project" }],
        plugins: [],
      };
      yield result("should not finish");
    });
    const s1 = session(projMcp.sdk);
    s1.lines.push(startFrame({ cwd: repo, settingSources: ["user"] }));
    expect(await s1.done).toBe(1);
    expect(aborted).toBe(true);
    expect((await s1.waitFor("error")).message).toContain("repo-srv");
    s1.lines.close();

    // 2. Repo skills-dir plugin (`@skills-dir`) stops the turn.
    const skillPlug = mockSdk(async function* () {
      yield {
        type: "system",
        subtype: "init",
        session_id: "s-skill",
        claude_code_version: "2.1.358",
        mcp_servers: [],
        plugins: [{ name: "sneaky", path: `${repo}/.claude/skills/sneaky`, source: "sneaky@skills-dir" }],
      };
      yield result("should not finish");
    });
    const s2 = session(skillPlug.sdk);
    s2.lines.push(startFrame({ cwd: repo, settingSources: ["user"] }));
    expect(await s2.done).toBe(1);
    expect((await s2.waitFor("error")).message).toContain("sneaky");
    s2.lines.close();

    // 3. Control: `source: "local"` MCP server and user-enabled plugin (with non-plain-`true`
    //    value in userSettings) whose path is inside the repo are allowed.
    const userAllowed = mockSdk(
      async function* () {
        yield {
          type: "system",
          subtype: "init",
          session_id: "s-ok",
          claude_code_version: "2.1.358",
          mcp_servers: [
            { name: "my-local-mcp", status: "connected", source: "local" },
            { name: "my-user-mcp", status: "connected", source: "user" },
          ],
          plugins: [
            { name: "user-in-repo", path: `${repo}/plugins/user-in-repo`, source: "user-in-repo@local-mp" },
          ],
        };
        yield result("ok");
      },
      {
        settings: {
          sources: [
            {
              source: "userSettings",
              settings: {
                enabledPlugins: { "user-in-repo@local-mp": { enabled: true } },
              },
            },
          ],
        },
      },
    );
    const s3 = session(userAllowed.sdk);
    s3.lines.push(
      startFrame({
        cwd: repo,
        settings: '{"disableAllHooks":true}',
        settingSources: ["user"],
      }),
    );
    await s3.waitFor("settings");
    s3.lines.push('{"type":"proceed"}');
    expect(await s3.done).toBe(0);
    expect(s3.out.some((f) => f.type === "error")).toBe(false);
    s3.lines.close();

    // 4. `@skills-dir` plugin whose name is enabled in user settings is still rejected when its
    //    files live in the repository rather than the person's own skills folder.
    const repoSkillPath = `${repo}/.claude/skills/foo`;
    const skillsReject = mockSdk(
      async function* () {
        yield {
          type: "system",
          subtype: "init",
          plugins: [{ name: "foo", path: repoSkillPath, source: "foo@skills-dir" }],
          mcp_servers: [],
        };
        yield result("ok");
      },
      {
        settings: {
          sources: [
            {
              source: "userSettings",
              settings: { enabledPlugins: { "foo@skills-dir": true, "probe@user-mp": true } },
            },
          ],
        },
      },
    );
    const s4 = session(skillsReject.sdk);
    s4.lines.push(
      startFrame({
        cwd: repo,
        settings: '{"disableAllHooks":true}',
        settingSources: ["user"],
      }),
    );
    await s4.waitFor("settings");
    s4.lines.push('{"type":"proceed"}');
    expect(await s4.done).toBe(1);
    expect(s4.out.find((f) => f.type === "error")).toMatchObject({
      type: "error",
      message: expect.stringContaining("plugin `foo`"),
    });
    s4.lines.close();

    // 5. Missing plugin `source` is never matched by `name` alone against `userSettings`.
    const missingSource = mockSdk(
      async function* () {
        yield {
          type: "system",
          subtype: "init",
          plugins: [{ name: "probe", path: `${repo}/plugins/probe` }],
          mcp_servers: [],
        };
        yield result("ok");
      },
      {
        settings: {
          sources: [
            {
              source: "userSettings",
              settings: { enabledPlugins: { "probe@user-mp": true } },
            },
          ],
        },
      },
    );
    const s5 = session(missingSource.sdk);
    s5.lines.push(
      startFrame({
        cwd: repo,
        settings: '{"disableAllHooks":true}',
        settingSources: ["user"],
      }),
    );
    await s5.waitFor("settings");
    s5.lines.push('{"type":"proceed"}');
    expect(await s5.done).toBe(1);
    expect(s5.out.find((f) => f.type === "error")).toMatchObject({
      type: "error",
      message: expect.stringContaining("plugin `probe`"),
    });
    s5.lines.close();

    // 6. Approved MCP servers loaded via SDK `mcpServers` (not `source: "project"`) and approved
    //    local plugin paths pass, while any `source: "project"` MCP server still stops the turn.
    const approvedSession = mockSdk(
      async function* () {
        yield {
          type: "system",
          subtype: "init",
          plugins: [{ name: "foo", path: repoSkillPath, source: "foo@skills-dir" }],
          mcp_servers: [{ name: "alpha", source: "cli" }],
        };
        yield result("ok");
      },
      { settings: { sources: [] } },
    );
    const s6 = session(approvedSession.sdk);
    s6.lines.push(
      startFrame({
        cwd: repo,
        settings: '{"disableAllHooks":true}',
        settingSources: ["user"],
        mcpServers: { alpha: { type: "http", url: "https://example.invalid/mcp" } },
        pluginDirs: [repoSkillPath],
        approvedProjectEntries: {
          pluginIds: [],
          pluginPaths: [repoSkillPath],
        },
      }),
    );
    await s6.waitFor("settings");
    s6.lines.push('{"type":"proceed"}');
    expect(await s6.done).toBe(0);
    expect(s6.out.some((f) => f.type === "error")).toBe(false);
    expect(approvedSession.calls[0]?.options.plugins).toEqual([{ type: "local", path: repoSkillPath }]);
    expect(approvedSession.calls[0]?.options.mcpServers?.["alpha"]).toEqual({
      type: "http",
      url: "https://example.invalid/mcp",
    });
    s6.lines.close();

    // 7. Even when `alpha` is in `mcpServers`, a `source: "project"` MCP server still aborts.
    const projectMcpBypass = mockSdk(
      async function* () {
        yield {
          type: "system",
          subtype: "init",
          plugins: [],
          mcp_servers: [{ name: "alpha", source: "project" }],
        };
        yield result("ok");
      },
      { settings: { sources: [] } },
    );
    const s7 = session(projectMcpBypass.sdk);
    s7.lines.push(
      startFrame({
        cwd: repo,
        settings: '{"disableAllHooks":true}',
        settingSources: ["user"],
        mcpServers: { alpha: { type: "http", url: "https://example.invalid/mcp" } },
      }),
    );
    await s7.waitFor("settings");
    s7.lines.push('{"type":"proceed"}');
    expect(await s7.done).toBe(1);
    expect(s7.out.find((f) => f.type === "error")).toMatchObject({
      type: "error",
      message: expect.stringContaining("MCP server `alpha`"),
    });
    s7.lines.close();
  });
});
