import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import UsageLimits from "../components/views/UsageLimits.svelte";
import { daemon, type DaemonStore } from "../stores/daemon.svelte";
import { OUTSIDE_ANTIGRAVITY_KEY, UsageStore, usage } from "../stores/usage.svelte";
import { normalizeOutsideRows, RANGE_MS } from "./model";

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
});

it("reads nothing until turned on, remembers the choice, and forgets the rows when off", async () => {
  const request = vi.fn(async () => [row]);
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
