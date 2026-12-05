import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { tammaAi } from "./brain.svelte";
import { normalizeBrainStatus } from "./tamma-ai";

afterEach(() => { tammaAi.reset(); vi.useRealTimers(); vi.restoreAllMocks(); });
const status = (enabled: boolean) => normalizeBrainStatus({ tamma_ai_enabled: enabled });
const pending = (id: string) => ({ pending: [{ run_id: "docs", wait_id: id, kind: "question" }] });

it("replaces the visible wait list after recovery and clears it when the service is turned off", async () => {
  vi.useFakeTimers();
  tammaAi.status = status(true);
  tammaAi.waitPollMs = 50;
  const request = vi.spyOn(daemon, "request").mockResolvedValueOnce(pending("first")).mockRejectedValueOnce("Offline").mockResolvedValueOnce(pending("second"));
  const stop = tammaAi.watchWaits();
  try {
    await vi.advanceTimersByTimeAsync(0);
    expect(tammaAi.waits.map(w => w.waitId)).toEqual(["first"]);
    await vi.advanceTimersByTimeAsync(50);
    expect(tammaAi.waits).toEqual([]);
    await vi.advanceTimersByTimeAsync(50);
    expect(tammaAi.waits.map(w => w.waitId)).toEqual(["second"]);
    tammaAi.status = status(false);
    await vi.advanceTimersByTimeAsync(50);
    expect(tammaAi.waits).toEqual([]);
    expect(request).toHaveBeenCalledTimes(3);
  } finally { stop(); }
});

it("stops scheduling reads if the app disconnects during an outstanding wait-list read", async () => {
  vi.useFakeTimers();
  tammaAi.status = status(true);
  let finish!: (reply: unknown) => void;
  const request = vi.spyOn(daemon, "request").mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  const stop = tammaAi.watchWaits();
  stop();
  finish(pending("last"));
  await vi.advanceTimersByTimeAsync(30000);
  expect(request).toHaveBeenCalledOnce();
  expect(vi.getTimerCount()).toBe(0);
});
