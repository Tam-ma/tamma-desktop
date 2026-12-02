import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import UsageLimits from "../components/views/UsageLimits.svelte";
import { daemon, type DaemonStore } from "../stores/daemon.svelte";
import UsageTab from "../components/usage/UsageTab.svelte";
import { OUTSIDE_ANTIGRAVITY_KEY, OUTSIDE_ROUNDS, UsageStore, usage } from "../stores/usage.svelte";
import { normalizeOutside, normalizeOutsideRows, RANGE_MS } from "./model";

const NOW = 1_800_000_000_000;

function memoryStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() {
      return m.size;
    },
    clear: () => m.clear(),
    getItem: (k) => m.get(k) ?? null,
    key: (i) => [...m.keys()][i] ?? null,
    removeItem: (k) => void m.delete(k),
    setItem: (k, v) => void m.set(k, String(v)),
  };
}

const row = {
  id: "antigravity-outside:agy:r-1", at: NOW - 1000, provider: "antigravity", account: "Outside Tamma",
  environment: "local", model: "gemini-3.1-pro", input: 10, output: 6, cacheRead: 100, cacheWrite: 0,
  speed: "standard", session: "conv-1",
};

it("turns host rows into usage records and drops malformed ones", () => {
  expect(normalizeOutsideRows(null)).toEqual([]);
  const out = normalizeOutsideRows([row, { ...row, id: "" }, { ...row, at: "soon" }, { ...row, input: -1, id: "x" }, 7]);
  expect(out).toHaveLength(2);
  expect(out[0]).toEqual({ ...row, speed: "standard" });
  expect(out[1]!.input).toBe(0);
  expect(normalizeOutside({ rows: [row], complete: false })).toEqual({ rows: [{ ...row }], complete: false, trimmed: false });
  expect(normalizeOutside({ rows: [row], complete: true, trimmed: true })).toEqual({ rows: [{ ...row }], complete: true, trimmed: true });
  expect(normalizeOutside({ rows: "x" })).toEqual({ rows: [], complete: true, trimmed: false });
  expect(normalizeOutside([row])).toEqual({ rows: [{ ...row }], complete: true, trimmed: false });
});

it("reads nothing until turned on, remembers the choice, and forgets the rows when off", async () => {
  const request = vi.fn(async () => ({ rows: [row], complete: true }));
  const storage = memoryStorage();
  const store = new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, storage, () => NOW);
  await store.loadOutside();
  expect(request).not.toHaveBeenCalled();
  expect(store.outsideState).toBe("off");

  await store.setIncludeOutside(true);
  expect(request).toHaveBeenCalledWith("antigravity_usage_outside", { sinceMs: NOW - RANGE_MS["90d"] });
  expect(store.outside).toHaveLength(1);
  expect(store.outsideState).toBe("ready");
  expect(storage.getItem(OUTSIDE_ANTIGRAVITY_KEY)).toBe("1");
  expect(new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, storage).includeOutside).toBe(true);

  await store.setIncludeOutside(false);
  expect(store.outside).toEqual([]);
  expect(store.outsideState).toBe("off");
  expect(storage.getItem(OUTSIDE_ANTIGRAVITY_KEY)).toBeNull();
});

it("asks again while the host is still reading, then shows the part it has with a note", async () => {
  const second = { ...row, id: "antigravity-outside:agy:r-2" };
  // Done on the second ask.
  const answers = [{ rows: [row], complete: false }, { rows: [row, second], complete: true }];
  const request = vi.fn(async () => answers.shift());
  const store = new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, null, () => NOW);
  const states: string[] = [];
  const done = store.setIncludeOutside(true);
  states.push(store.outsideState);
  await done;
  expect(request).toHaveBeenCalledTimes(2);
  expect(states).toEqual(["reading"]);
  expect(store.outside).toHaveLength(2);
  expect(store.outsideState).toBe("ready");

  // Never complete: asked a bounded number of times, then the part read so far stays.
  const never = vi.fn(async () => ({ rows: [row], complete: false }));
  const partial = new UsageStore({ request: never, state: { accounts: [] } } as unknown as DaemonStore, null, () => NOW);
  await partial.setIncludeOutside(true);
  expect(never).toHaveBeenCalledTimes(OUTSIDE_ROUNDS);
  expect(partial.outside).toHaveLength(1);
  expect(partial.outsideState).toBe("partial");
});

it("says what it is doing while it reads on, and when it only has part", async () => {
  let release: (v: unknown) => void = () => {};
  const request = vi
    .spyOn(daemon, "request")
    .mockResolvedValueOnce({ rows: [], complete: false } as never)
    .mockImplementationOnce(() => new Promise((resolve) => (release = resolve)) as never);
  try {
    render(UsageTab, { props: { now: NOW } });
    const loading = usage.setIncludeOutside(true);
    await vi.waitFor(() => expect(screen.getByTestId("outside-antigravity-continuing").textContent).toBe("Still reading Antigravity history…"));
    request.mockResolvedValue({ rows: [], complete: false } as never);
    release({ rows: [], complete: false });
    await loading;
    await vi.waitFor(() => expect(screen.getByTestId("outside-antigravity-partial")).toBeTruthy());
    expect(screen.queryByTestId("outside-antigravity-continuing")).toBeNull();
  } finally {
    await usage.setIncludeOutside(false);
    cleanup();
    vi.restoreAllMocks();
  }
});

/** A request whose answers the test hands out one at a time. */
function deferredRequests() {
  const pending: Array<(v: unknown) => void> = [];
  const request = vi.fn(() => new Promise((resolve) => pending.push(resolve)));
  const answer = async (v: unknown) => {
    await vi.waitFor(() => expect(pending.length).toBeGreaterThan(0));
    pending.shift()!(v);
  };
  return { request, answer, pending };
}

it("a second load while one is reading joins it instead of reading again", async () => {
  const { request, answer } = deferredRequests();
  const store = new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, null, () => NOW);
  const first = store.setIncludeOutside(true);
  // Reopening the view, or Refresh, during a cold read.
  const second = store.loadOutside();
  const third = store.loadOutside();
  expect(request).toHaveBeenCalledTimes(1);
  await answer({ rows: [row], complete: true });
  await Promise.all([first, second, third]);
  expect(request).toHaveBeenCalledTimes(1);
  expect(store.outsideState).toBe("ready");
  // Once finished, a new load reads again.
  const again = store.loadOutside();
  expect(request).toHaveBeenCalledTimes(2);
  await answer({ rows: [row], complete: true });
  await again;
});

it("cancelling stops the remaining rounds and ignores the answer in flight", async () => {
  const { request, answer, pending } = deferredRequests();
  const store = new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, null, () => NOW);
  const loading = store.setIncludeOutside(true);
  await answer({ rows: [row], complete: false });
  await vi.waitFor(() => expect(request).toHaveBeenCalledTimes(2));
  store.cancelOutside();
  pending.shift()!({ rows: [row, { ...row, id: "late" }], complete: false });
  await loading;
  expect(request).toHaveBeenCalledTimes(2);
  expect(store.outside).toHaveLength(1);
  // A load after cancelling starts afresh.
  const next = store.loadOutside();
  expect(request).toHaveBeenCalledTimes(3);
  await answer({ rows: [row], complete: true });
  await next;
  expect(store.outsideState).toBe("ready");
});

it("closing Usage & Limits stops asking for Antigravity history", { timeout: 30_000 }, async () => {
  vi.spyOn(usage, "refresh").mockResolvedValue();
  const answers: Array<(v: unknown) => void> = [];
  const request = vi.spyOn(daemon, "request").mockImplementation(() => new Promise((resolve) => answers.push(resolve)) as never);
  const reads = () => request.mock.calls.filter(([cmd]) => cmd === "antigravity_usage_outside").length;
  usage.includeOutside = true;
  try {
    const view = render(UsageLimits);
    await vi.waitFor(() => expect(reads()).toBe(1));
    view.unmount();
    answers.shift()!({ rows: [], complete: false });
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(reads()).toBe(1);
  } finally {
    await usage.setIncludeOutside(false);
    cleanup();
    vi.restoreAllMocks();
  }
});

it("says when only the newest calls are shown", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue({ rows: [row], complete: true, trimmed: true } as never);
  try {
    render(UsageTab, { props: { now: NOW } });
    await usage.setIncludeOutside(true);
    expect(usage.outsideTrimmed).toBe(true);
    await vi.waitFor(() => expect(screen.getByTestId("outside-antigravity-trimmed")).toBeTruthy());
    await usage.setIncludeOutside(false);
    expect(usage.outsideTrimmed).toBe(false);
    await vi.waitFor(() => expect(screen.queryByTestId("outside-antigravity-trimmed")).toBeNull());
  } finally {
    await usage.setIncludeOutside(false);
    cleanup();
    vi.restoreAllMocks();
  }
});

it("says so quietly when the files cannot be read here", async () => {
  const request = vi.fn(async () => {
    throw new Error("needs the desktop app");
  });
  const store = new UsageStore({ request, state: { accounts: [] } } as unknown as DaemonStore, null, () => NOW);
  await store.setIncludeOutside(true);
  expect(store.outside).toEqual([]);
  expect(store.outsideState).toBe("unavailable");
});

it("toggling it reads once and does not restart the view's checks", { timeout: 30_000 }, async () => {
  const refresh = vi.spyOn(usage, "refresh").mockResolvedValue();
  const request = vi.spyOn(daemon, "request").mockResolvedValue([] as never);
  const reads = () => request.mock.calls.filter(([cmd]) => cmd === "antigravity_usage_outside").length;
  try {
    render(UsageLimits);
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(reads()).toBe(0);
    await userEvent.click(screen.getByTestId("outside-antigravity").querySelector("input")!);
    expect(usage.includeOutside).toBe(true);
    await Promise.resolve();
    // The toggle's own read only: the view's open-time checks do not run again.
    expect(reads()).toBe(1);
    expect(refresh).toHaveBeenCalledTimes(1);
  } finally {
    await usage.setIncludeOutside(false);
    cleanup();
    vi.restoreAllMocks();
  }
});
