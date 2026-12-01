import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { openExternal } from "../shell/open-external";
vi.mock("../shell/open-external", () => ({ openExternal: vi.fn() }));
import { Updates } from "./updates.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), Channel: class {} }));
const call = vi.mocked(invoke);
const release = { version: "2.0.0", notes: "<b>Notes</b>", manual: false };
beforeEach(() => { call.mockReset(); });

it("checks, downloads and restarts only at the user's request", async () => {
  const store = new Updates();
  expect(call).not.toHaveBeenCalled();
  call.mockResolvedValueOnce(release);
  const check = store.check();
  expect(store.phase).toBe("checking");
  await check;
  expect(store.phase).toBe("available");
  call.mockImplementationOnce(async (_, args) => {
    (args as { progress: { onmessage(n: number): void } }).progress.onmessage(50);
  });
  const download = store.download();
  expect(store.phase).toBe("downloading");
  expect(store.percent).toBe(50);
  await download;
  expect(store.phase).toBe("ready");
  call.mockResolvedValueOnce(2);
  await store.install();
  expect(store.phase).toBe("confirm");
  expect(store.working).toBe(2);
  expect(call).toHaveBeenLastCalledWith("install_update", { confirmed: false });
  call.mockResolvedValueOnce(null);
  await store.install();
  expect(call).toHaveBeenCalledWith("install_update", { confirmed: true });
  expect(call).toHaveBeenLastCalledWith("plugin:process|restart");
});

it("retries a failed check and reports the installed version as current", async () => {
  const store = new Updates();
  call.mockRejectedValueOnce(new Error());
  await store.check();
  expect(store.phase).toBe("error");
  call.mockResolvedValueOnce(null);
  await store.retry();
  expect(store.phase).toBe("current");
});

it("opens the release page for Debian installations", async () => {
  const store = new Updates();
  call.mockResolvedValueOnce({ ...release, manual: true });
  await store.check();
  await store.download();
  expect(openExternal).toHaveBeenCalledWith("https://github.com/Tam-ma/tamma-desktop/releases/latest");
  expect(store.phase).toBe("available");
});
