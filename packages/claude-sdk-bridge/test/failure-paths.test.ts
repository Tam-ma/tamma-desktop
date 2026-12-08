import { expect, it, vi } from "vitest";
import { AsyncQueue, parseInbound, runBridge, type OutboundFrame, type SdkModule } from "../src/index.js";

const start = JSON.stringify({ type: "start", protocol: 2, prompt: "test", model: "" });

it("reports EOF before start and a synchronous query failure as terminal errors", async () => {
  for (const hasStart of [true, false]) {
    const lines = new AsyncQueue<string>();
    if (hasStart) lines.push(start);
    lines.close();
    const frames: OutboundFrame[] = [];
    const sdk: SdkModule = { query() { throw "x".repeat(3000); } };
    expect(await runBridge({ lines, write: f => frames.push(f) }, { loadSdk: async () => ({ sdk, version: null }) })).toBe(1);
    expect(frames.slice(1)).toEqual([
      { type: "error", message: hasStart ? "x".repeat(2048) + "…" : "input ended before `start`" },
      { type: "done" },
    ]);
  }
});

it.each(["absent", "rejects", "grace expires"] as const)("hard-aborts once when cooperative interrupt %s", async mode => {
  vi.useFakeTimers();
  try {
    const lines = new AsyncQueue<string>();
    lines.push(start);
    const frames: OutboundFrame[] = [];
    const sdk: SdkModule = { query({ options }) {
      return {
        ...(mode === "absent" ? {} : { interrupt: async () => {
          if (mode === "rejects") throw new Error("already closing");
        } }),
        async *[Symbol.asyncIterator]() {
          const aborted = new Promise<void>(resolve => options.abortController.signal.addEventListener("abort", () => resolve()));
          lines.push(" ");
          lines.push('{"type":"interrupt"}');
          lines.push('{"type":"interrupt"}');
          await aborted;
          yield { type: "result", cancelled: true };
        },
      };
    } };
    const done = runBridge({ lines, write: f => frames.push(f) }, { loadSdk: async () => ({ sdk, version: null }), interruptGraceMs: 3 });
    await vi.advanceTimersByTimeAsync(4);
    expect(await done).toBe(0);
    expect(frames.slice(1)).toEqual([{ type: "sdk_message", message: { type: "result", cancelled: true } }, { type: "done" }]);
    lines.close();
  } finally { vi.useRealTimers(); }
});

it("denies a cancelled tool request even if a late approval follows", async () => {
  const lines = new AsyncQueue<string>();
  const cancel = new AbortController();
  lines.push(start);
  const sdk: SdkModule = { query: ({ options }) => ({
    async *[Symbol.asyncIterator]() {
      const permission = await options.canUseTool("read", {}, { signal: cancel.signal });
      yield { type: "result", permission };
    },
  }) };
  const frames: OutboundFrame[] = [];
  await runBridge({ lines, write(frame) {
    frames.push(frame);
    if (frame.type === "approval_request") {
      cancel.abort();
      lines.push(JSON.stringify({ type: "approval", requestId: frame.requestId, behavior: "allow" }));
    }
  } }, { loadSdk: async () => ({ sdk, version: null }) });
  lines.close();
  expect(frames.at(-2)).toEqual({ type: "sdk_message", message: { type: "result", permission: { behavior: "deny", message: "the turn was cancelled" } } });
});

it.each([
  ['{"type":"approval","requestId":"a","behavior":"allow","scope":"forever"}', "scope"],
  ['{"type":"user"}', "missing field"],
])("rejects incomplete or unsupported wire fields", (frame, reason) => {
  expect(() => parseInbound(frame)).toThrow(reason);
});

it("preserves the default denial after the tool signal fires late", async () => {
  const lines = new AsyncQueue<string>();
  const cancel = new AbortController();
  lines.push(start);
  const sdk: SdkModule = { query: ({ options }) => ({
    async *[Symbol.asyncIterator]() {
      const permission = await options.canUseTool("read", {}, { signal: cancel.signal });
      cancel.abort();
      yield { type: "result", permission };
    },
  }) };
  const frames: OutboundFrame[] = [];
  await runBridge({ lines, write(frame) {
    frames.push(frame);
    if (frame.type === "approval_request") lines.push(JSON.stringify({ type: "approval", requestId: frame.requestId, behavior: "deny" }));
  } }, { loadSdk: async () => ({ sdk, version: null }) });
  lines.close();
  expect(frames.at(-2)).toMatchObject({ message: { permission: { behavior: "deny", message: "denied by Tamma" } } });
});

it("drops late steering once the SDK result is emitted", async () => {
  const lines = new AsyncQueue<string>();
  lines.push(start);
  const sdk: SdkModule = { query: ({ prompt }) => ({
    async *[Symbol.asyncIterator]() {
      const reader = prompt[Symbol.asyncIterator]();
      await reader.next();
      yield { type: "result" };
      lines.push('{"type":"user","text":"late"}');
      // Closing input lets the pump retire normally, including any queued steering frame.
      lines.close();
      yield { type: "system", inputFinished: (await reader.next()).done };
    },
  }) };
  const frames: OutboundFrame[] = [];
  await runBridge({ lines, write: f => frames.push(f) }, { loadSdk: async () => ({ sdk, version: null }) });
  expect(frames.at(-2)).toEqual({ type: "sdk_message", message: { type: "system", inputFinished: true } });
});

it("emits one terminal error when the SDK and the driver's input both fail", async () => {
  const lines = new AsyncQueue<string>();
  lines.push(start);
  let inputStopped!: () => void;
  const stopped = new Promise<void>(resolve => { inputStopped = resolve; });
  const sdk: SdkModule = { query: ({ options }) => {
    options.abortController.signal.addEventListener("abort", inputStopped, { once: true });
    return { [Symbol.asyncIterator]() { return { next: async () => { throw new Error("SDK stream failed"); } }; } };
  } };
  const frames: OutboundFrame[] = [];
  const exitCode = await runBridge({ lines, write: frame => frames.push(frame) }, { loadSdk: async () => ({ sdk, version: null }) });
  lines.push(start);
  await stopped;
  lines.close();
  expect(exitCode).toBe(1);
  expect(frames.slice(1)).toEqual([{ type: "error", message: "SDK stream failed" }, { type: "done" }]);
});
