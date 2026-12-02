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
  expect(normalizeOutside({ rows: [row], complete: false })).toEqual({ rows: [{ ...row }], complete: false });
  expect(normalizeOutside({ rows: [row], complete: true }).complete).toBe(true);
  expect(normalizeOutside({ rows: "x" })).toEqual({ rows: [], complete: true });
  expect(normalizeOutside([row])).toEqual({ rows: [{ ...row }], complete: true });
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
