import { invoke } from "@tauri-apps/api/core";
import { afterEach, expect, it, vi } from "vitest";
import { openExternal } from "../shell/open-external";
import { Updates } from "./updates.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), Channel: class {} }));
vi.mock("../shell/open-external", () => ({ openExternal: vi.fn() }));
afterEach(() => vi.resetAllMocks());

it("ignores overlapping actions until the host finishes checking and downloading", async () => {
  const store = new Updates();
  let finish!: (release: unknown) => void;
  vi.mocked(invoke).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const check = store.check();
  await Promise.all([store.download(), store.install(), store.check()]);
  expect(store.phase).toBe("checking");
  expect(invoke).toHaveBeenCalledTimes(1);
  finish({ version: "2", notes: null, manual: false });
  await check;
  vi.mocked(invoke).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const download = store.download();
  await Promise.all([store.install(), store.check(), store.download()]);
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(store.phase).toBe("downloading");
  finish(null);
  await download;
  expect(store.phase).toBe("ready");
});

it("retries the failed download and asks again about active work after install failure", async () => {
  const store = new Updates();
  vi.mocked(invoke).mockResolvedValueOnce({ version: "2", manual: false }).mockRejectedValueOnce(new Error("network"));
  await store.check();
  await store.download();
  expect([store.phase, store.failed]).toEqual(["error", "download"]);
  vi.mocked(invoke).mockResolvedValueOnce(null);
  await store.retry();
  expect(store.phase).toBe("ready");
  vi.mocked(invoke).mockRejectedValueOnce(new Error("host unavailable")).mockResolvedValueOnce(3);
  await store.install();
  expect([store.phase, store.failed]).toEqual(["error", "install"]);
  await store.retry();
  expect([store.phase, store.working]).toEqual(["confirm", 3]);
  expect(invoke).toHaveBeenLastCalledWith("install_update", { confirmed: false });
});

it("retries the system-browser handoff after a manual update link fails", async () => {
  const store = new Updates();
  vi.mocked(invoke).mockResolvedValueOnce({ version: "2", manual: true });
  vi.mocked(openExternal).mockRejectedValueOnce(new Error("browser unavailable")).mockResolvedValueOnce(null);
  await store.check();
  await store.download();
  expect([store.phase, store.failed]).toEqual(["error", "link"]);
  await store.retry();
  expect(store.phase).toBe("available");
  expect(openExternal).toHaveBeenCalledTimes(2);
  expect(invoke).toHaveBeenCalledTimes(1);
});
