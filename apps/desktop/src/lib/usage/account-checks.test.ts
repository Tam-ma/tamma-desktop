import { afterEach, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/svelte";
import AccountLimits from "../components/usage/AccountLimits.svelte";
import type { DaemonStore } from "../stores/daemon.svelte";
import { AUTO_CHECK_MS, UsageStore, usage } from "../stores/usage.svelte";
import { normalizeQuotaSnapshot } from "./limits";

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); usage.reset(); });

it("checks eligible accounts on startup and at the jittered interval, and stops on disconnect", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  const ready = { instance_id: "work", check_enabled: true };
  const request = vi.fn(async (_cmd: string, {op}: {op: {op: string; instance_id?: string}}) => {
    if (op.op === "quota_snapshot") return { accounts: [ready, {instance_id: "signed-out", check_enabled: false}] };
    if (op.op === "quota_probe") return {usage: ready};
    return {};
  });
  const store = new UsageStore({request, state: {accounts: []}} as unknown as DaemonStore, null);
  const stop = store.startChecks();
  const probes = () => request.mock.calls.filter(([, {op}]) => op.op === "quota_probe").map(([, {op}]) => op.instance_id);
  await vi.advanceTimersByTimeAsync(0);
  expect(probes()).toEqual(["work"]);
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS * 1.5 - 1);
  expect(probes()).toHaveLength(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(probes()).toEqual(["work", "work"]);
  stop();
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS * 2);
  expect(probes()).toHaveLength(2);
});

it("shows the check failure beside the last known allowance", () => {
  usage.snapshot = normalizeQuotaSnapshot({accounts: [{instance_id: "work", checked_at_ms: 1000, stale: true,
    unavailable: {reason: "probe_failed", message: "Claude Code could not read account limits"},
    windows: [{id: "weekly", label: "Weekly", used_percent: 27}],
  }]});
  render(AccountLimits, {id: "work"});
  expect(screen.getByText("Claude Code could not read account limits")).toBeInTheDocument();
  expect(screen.getByText(/Weekly · 73% left/)).toBeInTheDocument();
});
