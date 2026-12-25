import { afterEach, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/svelte";
import LimitsTab from "../components/usage/LimitsTab.svelte";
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
  render(LimitsTab, {now: 1000});
  expect(screen.getByText("Claude Code could not read account limits")).toBeInTheDocument();
  expect(screen.getByText(/Weekly · 73% left/)).toBeInTheDocument();
});

function pending<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return {promise, resolve};
}

const account = (id: string, time: number) => ({instance_id: id, checked_at_ms: time});
type Operation = {op: string; instance_id?: string};

function usageStore(handle: (operation: Operation) => unknown): UsageStore {
  const request = async (_command: string, {op}: {op: Operation}) => handle(op);
  return new UsageStore({request, state: {accounts: []}} as unknown as DaemonStore, null);
}

it("bounds slow probes across manual checks and the automatic queue", async () => {
  vi.useFakeTimers();
  const ids = Array.from({length: 40}, (_, i) => String(i));
  let active = 0;
  let peak = 0;
  const started: string[] = [];
  const store = usageStore(async (op) => {
    if (op.op === "quota_snapshot") return {accounts: ids.map((id) => account(id, 1))};
    if (op.op !== "quota_probe") return {};
    started.push(op.instance_id!);
    peak = Math.max(peak, ++active);
    await new Promise((resolve) => setTimeout(resolve, 100));
    active--;
    return {usage: account(op.instance_id!, 2)};
  });
  const all = store.checkAll();
  const manual = store.checkAccount("39");
  await vi.advanceTimersByTimeAsync(0);
  expect(started).toHaveLength(3);
  await vi.runAllTimersAsync();
  await Promise.all([all, manual]);
  expect(peak).toBe(3);
  expect(started.sort()).toEqual(ids.sort());
});

it.each(["snapshot", "probe"])("preserves the newer account reading when an older %s arrives late", async (late) => {
  vi.useFakeTimers();
  const budget = pending<object>();
  const probe = pending<object>();
  const store = usageStore((op) => {
    if (op.op === "budget_status") return budget.promise;
    if (op.op === "quota_probe") return probe.promise;
    return {accounts: [account("work", late === "snapshot" ? 1 : 2), account("other", 3)]};
  });
  const check = store.checkAccount("work");
  const read = store.refresh({force: true});
  if (late === "snapshot") {
    probe.resolve({usage: account("work", 2)});
    await check;
    budget.resolve({});
  } else {
    budget.resolve({});
    await read;
    probe.resolve({usage: account("work", 1)});
  }
  await Promise.all([check, read]);
  expect(store.accounts.find((a) => a.id === "work")?.checkedAt).toBe(2);
  expect(store.accounts.find((a) => a.id === "other")?.checkedAt).toBe(3);
});

it.each([true, false])("disposal cancels remaining work with snapshot pending=%s", async (beforeSnapshot) => {
  vi.useFakeTimers();
  const read = pending<object>();
  const slowProbe = pending<object>();
  let probes = 0;
  const store = usageStore((op) => {
    if (op.op === "quota_snapshot") return read.promise;
    if (op.op !== "quota_probe") return {};
    probes++;
    return slowProbe.promise;
  });
  const stop = store.startChecks();
  if (beforeSnapshot) stop();
  read.resolve({accounts: Array.from({length: 12}, (_, i) => account(String(i), 1))});
  await vi.advanceTimersByTimeAsync(0);
  if (!beforeSnapshot) stop();
  slowProbe.resolve({usage: account("0", 2)});
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS * 3);
  expect(probes).toBe(beforeSnapshot ? 0 : 3);
  expect(store.snapshot).toBeNull();
  expect(store.failures).toEqual({});
});

it.each([true, false])("uses explicit unsupported status with passive windows or an empty successful read: %s", (unsupported) => {
  vi.useFakeTimers();
  usage.snapshot = normalizeQuotaSnapshot({accounts: [{
    ...account("work", 10), unavailable: unsupported ? {reason: "unsupported"} : null,
    windows: unsupported ? [{id: "weekly", label: "Weekly", used_percent: 40}] : [],
  }]});
  render(LimitsTab, {now: 10});
  expect(Boolean(screen.queryByText("This tool doesn't report its limits"))).toBe(unsupported);
  if (unsupported) expect(screen.getByText(/Weekly · 60% left/)).toBeInTheDocument();
});

it("skips an interval when the previous automatic batch is still running", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0);
  const slow = pending<object>();
  let reads = 0;
  const store = usageStore((op) => {
    if (op.op === "quota_snapshot") {
      reads++;
      return {accounts: [account("slow", 1)]};
    }
    return op.op === "quota_probe" ? slow.promise : {};
  });
  const stop = store.startChecks();
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS * 2);
  expect(reads).toBe(1);
  slow.resolve({usage: account("slow", 2)});
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS);
  expect(reads).toBe(2);
  stop();
});

it("skips known unsupported accounts on startup and later ticks and allows explicit retries", async () => {
  vi.useFakeTimers();
  let probes = 0;
  const store = usageStore((op) => {
    const row = {...account("acp", 2), probe_supported: false};
    if (op.op === "quota_snapshot") return {accounts: [row]};
    if (op.op === "quota_probe") probes++;
    return {usage: row};
  });
  const stop = store.startChecks();
  await vi.advanceTimersByTimeAsync(AUTO_CHECK_MS * 3);
  expect(probes).toBe(0);
  await store.checkAll({manual: true});
  await store.checkAccount("acp");
  expect(probes).toBe(2);
  stop();
});

it("shows a plain transport failure and clears it after a successful snapshot", async () => {
  vi.useFakeTimers();
  const store = usageStore((op) => {
    if (op.op === "quota_probe") throw new Error("private IPC detail");
    return {accounts: [account("work", 12)]};
  });
  await store.checkAccount("work");
  expect(store.failures["work"]).toBeGreaterThan(0);
  await store.refresh({force: true});
  expect(store.failures).toEqual({});
});

it("discards in-flight tryAgain results and errors started before reset()", async () => {
  const firstReply = pending<object>();
  const secondReply = pending<object>();
  let snapshotCalls = 0;
  let tryCall = 0;
  const store = usageStore((op) => {
    if (op.op === "quota_snapshot") {
      snapshotCalls++;
      return {accounts: []};
    }
    if (op.op === "limits_try_again") {
      tryCall++;
      return tryCall === 1 ? firstReply.promise : secondReply.promise;
    }
    return {};
  });

  // Start a retry on the previous connection, then reconnect (reset).
  const stale = store.tryAgain("old-acct");
  expect(store.trying["old-acct"]).toBe(true);
  store.reset();
  expect(store.trying).toEqual({});
  expect(store.tried).toEqual({});

  // Start a fresh retry on the new connection for the same account id.
  const current = store.tryAgain("old-acct");
  expect(store.trying["old-acct"]).toBe(true);

  // Stale response lands late: must not write tried, trigger refresh, or clear current trying flag.
  firstReply.resolve({status: "back"});
  await stale;
  expect(store.tried).toEqual({});
  expect(store.trying["old-acct"]).toBe(true);
  expect(snapshotCalls).toBe(0);

  // Current response lands: writes tried, refreshes snapshot, clears trying.
  secondReply.resolve({status: "still_out"});
  await current;
  expect(store.tried["old-acct"]).toBe("still_out");
  expect(store.trying["old-acct"]).toBeUndefined();
  expect(snapshotCalls).toBe(1);

  // Also verify a stale rejection after reset() does not overwrite state.
  let rejectStale!: (reason?: unknown) => void;
  const staleRejectStore = usageStore((op) => {
    if (op.op === "limits_try_again") {
      return new Promise((_, reject) => { rejectStale = reject; });
    }
    return {};
  });
  const staleErr = staleRejectStore.tryAgain("old-acct");
  staleRejectStore.reset();
  rejectStale(new Error("previous connection closed"));
  await staleErr;
  expect(staleRejectStore.tried).toEqual({});
  expect(staleRejectStore.trying).toEqual({});
});

it("tells a person's check from one that runs by itself", async () => {
  const slow = pending<object>();
  const sent: Array<boolean | undefined> = [];
  const store = usageStore((op) => {
    if (op.op !== "quota_probe") return {accounts: [account("work", 1)]};
    sent.push((op as {person?: boolean}).person);
    return sent.length === 1 ? slow.promise : {usage: account("work", 2)};
  });
  const own = store.checkAll();
  await vi.waitFor(() => expect(sent).toEqual([undefined]));
  // Pressed meanwhile: it still gets its own check.
  const pressed = store.checkAll({manual: true});
  slow.resolve({usage: account("work", 1)});
  await Promise.all([own, pressed]);
  expect(sent).toEqual([undefined, true]);
});
