import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { openExternal } from "../shell/open-external";
import { DAILY_CHECK_MS, UPDATES_STORAGE_KEY, Updates, WAKE_CHECK_MS } from "./updates.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), Channel: class {} }));
vi.mock("../shell/open-external", () => ({ openExternal: vi.fn() }));

const call = vi.mocked(invoke);
const release = (version = "2.0.0", manual = false) => ({ version, notes: `Notes for ${version}`, manual });
const flush = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

function createMemoryStorage(): Storage {
  const data = new Map<string, string>();
  return {
    get length() {
      return data.size;
    },
    clear() {
      data.clear();
    },
    getItem(key: string) {
      return data.has(key) ? data.get(key)! : null;
    },
    key(index: number) {
      return [...data.keys()][index] ?? null;
    },
    removeItem(key: string) {
      data.delete(key);
    },
    setItem(key: string, value: string) {
      data.set(key, value);
    },
  };
}

describe("automatic update checks", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-01T10:00:00.000Z"));
    call.mockReset();
    vi.mocked(openExternal).mockReset();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("checks once at start, announces a newer version, and never downloads or installs automatically", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call.mockResolvedValueOnce(release("2.0.0"));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await vi.waitFor(() => expect(announced).toEqual(["2.0.0"]));
      expect(store.phase).toBe("available");
      expect(store.release?.version).toBe("2.0.0");
      expect(call).toHaveBeenCalledTimes(1);
      expect(call).toHaveBeenCalledWith("check_update");
      expect(call).not.toHaveBeenCalledWith("download_update", expect.anything());
      expect(call).not.toHaveBeenCalledWith("install_update", expect.anything());
      expect(call).not.toHaveBeenCalledWith("plugin:process|restart");
      expect(openExternal).not.toHaveBeenCalled();
    } finally {
      stop();
    }
  });

  it("never opens the external download link automatically for manual-download packages", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call.mockResolvedValueOnce(release("2.0.0", true));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await vi.waitFor(() => expect(announced).toEqual(["2.0.0"]));
      expect(call).toHaveBeenCalledTimes(1);
      expect(call).toHaveBeenCalledWith("check_update");
      expect(openExternal).not.toHaveBeenCalled();
    } finally {
      stop();
    }
  });

  it("checks once a day while running using the clock", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce(release("2.1.0"));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(1));

      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS - 1_000);
      expect(call).toHaveBeenCalledTimes(1);

      await vi.advanceTimersByTimeAsync(1_000);
      expect(call).toHaveBeenCalledTimes(2);
      expect(announced).toEqual([]);

      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(3);
      expect(announced).toEqual(["2.1.0"]);
    } finally {
      stop();
    }
  });

  it("checks promptly when the computer slept past the daily check time (on focus or wake slice)", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce(release("2.2.0"))
      .mockResolvedValueOnce(release("2.3.0"));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await flush();
      expect(call).toHaveBeenCalledTimes(1);

      // Simulate 30 hours of OS sleep: wall clock advances without timers ticking.
      vi.setSystemTime(Date.now() + DAILY_CHECK_MS + 6 * 60 * 60 * 1000);
      window.dispatchEvent(new Event("focus"));
      await flush();
      expect(call).toHaveBeenCalledTimes(2);
      expect(announced).toEqual(["2.2.0"]);

      // A subsequent focus right after wake does not trigger an extra request.
      window.dispatchEvent(new Event("focus"));
      await flush();
      expect(call).toHaveBeenCalledTimes(2);

      // Simulate another 30 hours of sleep with no focus event: the wake-check slice catches up.
      vi.setSystemTime(Date.now() + DAILY_CHECK_MS + 6 * 60 * 60 * 1000);
      await vi.advanceTimersByTimeAsync(WAKE_CHECK_MS);
      await flush();
      expect(call).toHaveBeenCalledTimes(3);
      expect(announced).toEqual(["2.2.0", "2.3.0"]);
    } finally {
      stop();
    }
  });

  it("announces each version at most once across restarts and announces again for a newer version", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call
      .mockResolvedValueOnce(release("2.0.0"))
      .mockResolvedValueOnce(release("2.0.0"))
      .mockResolvedValueOnce(release("2.0.1"));

    // First run announces 2.0.0 and persists it.
    const first = new Updates(storage);
    const stop1 = first.startAutoCheck((r) => announced.push(r.version));
    await vi.waitFor(() => expect(announced).toEqual(["2.0.0"]));
    stop1();

    expect(JSON.parse(storage.getItem(UPDATES_STORAGE_KEY) ?? "{}")).toEqual({
      autoCheck: true,
      announcedVersion: "2.0.0",
    });

    // Restart: same version is staged for Settings > Updates, but NOT announced again.
    const second = new Updates(storage);
    const stop2 = second.startAutoCheck((r) => announced.push(r.version));
    await flush();
    expect(call).toHaveBeenCalledTimes(2);
    expect(second.phase).toBe("available");
    expect(second.release?.version).toBe("2.0.0");
    expect(announced).toEqual(["2.0.0"]);

    // Next day, a newer version 2.0.1 arrives and IS announced once.
    await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
    await flush();
    expect(announced).toEqual(["2.0.0", "2.0.1"]);
    stop2();
  });

  it("makes zero automatic requests when the switch is off, while manual check still works", async () => {
    const storage = createMemoryStorage();
    const initial = new Updates(storage);
    expect(initial.autoCheck).toBe(true);
    initial.setAutoCheck(false);
    expect(initial.autoCheck).toBe(false);

    // Restart with the switch persisted off.
    const store = new Updates(storage);
    expect(store.autoCheck).toBe(false);
    const announced: string[] = [];
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(2 * DAILY_CHECK_MS);
      vi.setSystemTime(Date.now() + 2 * DAILY_CHECK_MS);
      window.dispatchEvent(new Event("focus"));
      window.dispatchEvent(new Event("online"));
      await Promise.resolve();

      expect(call).not.toHaveBeenCalled();
      expect(announced).toEqual([]);

      // Manual check still works even with automatic checks off.
      call.mockResolvedValueOnce(release("3.0.0"));
      await store.check();
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.phase).toBe("available");
      expect(store.release?.version).toBe("3.0.0");
    } finally {
      stop();
    }
  });

  it("shows nothing on offline or failed automatic checks and retries at the next daily time", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    call
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(release("2.5.0"));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(1));
      await Promise.resolve();

      expect(store.phase).toBe("idle");
      expect(store.release).toBeNull();
      expect(announced).toEqual([]);

      // Coming back online before the next scheduled time does not retry early.
      window.dispatchEvent(new Event("online"));
      await Promise.resolve();
      expect(call).toHaveBeenCalledTimes(1);

      // Next regular daily check succeeds.
      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      await vi.waitFor(() => expect(announced).toEqual(["2.5.0"]));
      expect(store.phase).toBe("available");
      expect(store.release?.version).toBe("2.5.0");
    } finally {
      stop();
    }
  });

  it("never disturbs a manual check, a person-found update, a download, or an install in progress", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    const store = new Updates(storage);

    // 1. Manual check in progress when start/daily automatic check fires.
    let finishManualCheck!: (value: ReturnType<typeof release> | null) => void;
    call.mockImplementationOnce(() => new Promise((resolve) => { finishManualCheck = resolve; }));
    const manualCheck = store.check();
    expect(store.phase).toBe("checking");

    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await Promise.resolve();
      // Only the manual check call exists; automatic check did not fire.
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.phase).toBe("checking");

      // Manual check finishes with 2.0.0 (found by the person).
      finishManualCheck(release("2.0.0"));
      await manualCheck;
      expect(store.phase).toBe("available");
      expect(store.release?.version).toBe("2.0.0");

      // 2. Next day: must NOT replace the update already found by the person.
      call.mockResolvedValueOnce(release("9.9.9"));
      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.release?.version).toBe("2.0.0");
      expect(announced).toEqual([]);

      // 3. Download in progress: daily check must not disturb it.
      let finishDownload!: () => void;
      call.mockReset();
      call.mockImplementationOnce(async (_cmd, args) => {
        (args as { progress: { onmessage(n: number): void } }).progress.onmessage(35);
        return new Promise<void>((resolve) => { finishDownload = resolve; });
      });
      const downloading = store.download();
      expect(store.phase).toBe("downloading");
      expect(store.percent).toBe(35);

      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(1);
      expect(call).toHaveBeenCalledWith("download_update", expect.anything());
      expect(store.phase).toBe("downloading");
      expect(store.percent).toBe(35);

      finishDownload();
      await downloading;
      expect(store.phase).toBe("ready");

      // 4. Ready to install: daily check must not disturb it.
      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.phase).toBe("ready");

      // 5. Install in progress: daily check must not disturb it.
      let finishInstall!: (value: number | null) => void;
      call.mockImplementationOnce(() => new Promise((resolve) => { finishInstall = resolve; }));
      const installing = store.install();
      expect(store.phase).toBe("installing");

      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(2);
      expect(store.phase).toBe("installing");

      // 6. Confirming active agents: daily check must not disturb it.
      finishInstall(2);
      await installing;
      expect(store.phase).toBe("confirm");
      expect(store.working).toBe(2);

      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(2);
      expect(store.phase).toBe("confirm");
      expect(announced).toEqual([]);
    } finally {
      stop();
    }
  });

  it("leaves a failed download or install staged for retry without running automatic checks", async () => {
    const storage = createMemoryStorage();
    const store = new Updates(storage);
    call
      .mockResolvedValueOnce(release("2.0.0"))
      .mockRejectedValueOnce(new Error("network drop"));
    await store.check();
    await store.download();
    expect([store.phase, store.failed]).toEqual(["error", "download"]);

    const announced: string[] = [];
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(2);
      expect([store.phase, store.failed, store.release?.version]).toEqual(["error", "download", "2.0.0"]);
      expect(announced).toEqual([]);
    } finally {
      stop();
    }
  });

  it("promotes an in-flight automatic check cleanly when the person triggers a manual check", async () => {
    const storage = createMemoryStorage();
    const announced: string[] = [];
    let finish!: (value: ReturnType<typeof release> | null) => void;
    call.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));

    const store = new Updates(storage);
    const stop = store.startAutoCheck((r) => announced.push(r.version));
    try {
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.phase).toBe("idle");

      const manual = store.check();
      expect(store.phase).toBe("checking");
      expect(call).toHaveBeenCalledTimes(1);

      finish(release("2.4.0"));
      await manual;
      expect(store.phase).toBe("available");
      expect(store.release?.version).toBe("2.4.0");
      expect(announced).toEqual([]);

      // Because the person owns this update, the next day's check does not replace it.
      call.mockResolvedValueOnce(release("9.9.9"));
      await vi.advanceTimersByTimeAsync(DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(1);
      expect(store.release?.version).toBe("2.4.0");
    } finally {
      stop();
    }
  });

  it("stops scheduled checks when switched off while running and resumes without spamming when switched back on", async () => {
    const storage = createMemoryStorage();
    call.mockResolvedValue(null);
    const store = new Updates(storage);
    const stop = store.startAutoCheck(() => {});
    try {
      await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(1));

      store.setAutoCheck(false);
      await vi.advanceTimersByTimeAsync(2 * DAILY_CHECK_MS);
      expect(call).toHaveBeenCalledTimes(1);

      // Past due when re-enabled -> checks once and resumes daily cadence.
      store.setAutoCheck(true);
      await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(2));

      // Toggling off and right back on before the next due time does not make an extra request.
      store.setAutoCheck(false);
      store.setAutoCheck(true);
      await Promise.resolve();
      expect(call).toHaveBeenCalledTimes(2);
    } finally {
      stop();
    }
  });
});
