import { afterEach, expect, it, vi } from "vitest";
import { defaultDeps } from "@tamma/saqr-relay/host-do";
import { silentLogger } from "@tamma/saqr-relay/logger";
import { buildWakePayload } from "@tamma/saqr-protocol/push";
import { BucketRegistry } from "@tamma/saqr-relay/rate-limit";
import { RelayHarness } from "./harness/runtime.js";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("writes numeric counters as a single JSON record and honors the silent logger", () => {
  const output: string[] = [];
  vi.spyOn(console, "log").mockImplementation((line: string) => { output.push(line); });
  defaultDeps(new RelayHarness().env).logger.log("hold.flushed", { count: 2 });
  silentLogger.log("sweep");
  expect(output.map(line => JSON.parse(line))).toEqual([{ relay: "hold.flushed", count: 2 }]);
});

it("chooses the configured wake gateway and propagates a failed delivery", async () => {
  const requests: Request[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    requests.push(new Request(url, init));
    return new Response(null, { status: 503 });
  });
  const { env } = new RelayHarness();
  const route = { endpointRef: "test:phone" };
  const payload = buildWakePayload("test_wake");
  await defaultDeps(env).pushTrigger.trigger(route, payload);
  const deps = defaultDeps({ ...env, PUSH_GATEWAY_URL: "https://gateway.example/wake" });
  await expect(deps.pushTrigger.trigger(route, payload)).rejects.toThrow("503");
  expect(requests).toHaveLength(1);
  const [request] = requests;
  expect(request?.url).toBe("https://gateway.example/wake");
  expect(request?.headers.has("authorization")).toBe(false);
  expect(await request?.json()).toEqual({ endpointRef: "test:phone", payload: { wakeCode: "test_wake" } });
});

it("retains tokens across a refused batch and refills at the reported deadline", () => {
  const registry = new BucketRegistry(3);
  const entry = (key: string, amount: number) => ({ key, amount, spec: { ratePerSec: 2, burst: 3 } });
  expect(registry.takeAll([entry("device:one", 3)], 0)).toEqual({ ok: true });
  expect(registry.takeAll([entry("host", 3), entry("device:one", 1)], 250)).toEqual({ ok: false, retryAfterMs: 250 });
  expect(registry.takeAll([entry("host", 3), entry("device:one", 1)], 500)).toEqual({ ok: true });
  registry.forgetPrefix("device:");
  expect(registry.takeAll([entry("device:one", 3)], 500)).toEqual({ ok: true });
  expect(registry.takeAll([entry("host", 4)], 500)).toEqual({ ok: false, retryAfterMs: Number.MAX_SAFE_INTEGER });
  expect(registry.takeAll([entry("host", 1)], 500)).toEqual({ ok: false, retryAfterMs: 500 });
});
