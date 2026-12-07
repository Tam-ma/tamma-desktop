import { invoke, isTauri } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { probeAllDrivers, probeProviderCli, PROVIDERS_STORAGE_KEY, ProviderSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: vi.fn() }));
beforeEach(() => vi.mocked(isTauri).mockReturnValue(true));
afterEach(() => { vi.restoreAllMocks(); vi.mocked(invoke).mockReset(); localStorage.clear(); });

it("returns usable host detections to the account wizard while the daemon is offline", async () => {
  vi.mocked(invoke).mockResolvedValue([{ driver: "codex", version: "2", installed: true }, null, {}]);
  expect(await probeAllDrivers(["codex", "claudeAgent"], false)).toMatchObject([{ driver: "codex", installed: true, version: "2" }]);
  expect(invoke).toHaveBeenCalledWith("detect_providers", { drivers: ["codex", "claudeAgent"] });
});

it.each(["refused", "malformed"])("leaves the offline wizard with an empty detection list on a %s reply", async outcome => {
  if (outcome === "refused") vi.mocked(invoke).mockRejectedValue("Host unavailable");
  else vi.mocked(invoke).mockResolvedValue({});
  expect(await probeAllDrivers(["codex"], false)).toEqual([]);
});

it.each(["/fixtures/codex", " "])("uses the host to check a selected driver after its daemon probe fails", async binary => {
  vi.spyOn(daemon, "request").mockRejectedValue("Daemon unavailable");
  vi.mocked(invoke).mockResolvedValue({ driver: "codex", installed: false, binary_name: "codex" });
  expect(await probeProviderCli({ driver: "codex", binary, daemonOnline: true })).toMatchObject({ driver: "codex", installed: false });
  expect(invoke).toHaveBeenCalledWith("detect_provider", { driver: "codex", binary: binary.trim() || null });
});

it("leaves a failed host probe unknown and never substitutes that machine-wide result for an account probe", async () => {
  vi.mocked(invoke).mockRejectedValue("Unavailable");
  expect(await probeProviderCli({ driver: "codex", daemonOnline: false })).toBeNull();
  expect(await probeProviderCli({ driver: "codex", instanceId: "work", daemonOnline: false })).toBeNull();
  expect(invoke).toHaveBeenCalledTimes(1);
});

it("opens settings with empty accounts and model preferences after a corrupt cache, then accepts a fresh daemon list", () => {
  localStorage.setItem(PROVIDERS_STORAGE_KEY, "{partial");
  const store = new ProviderSettingsStore(localStorage);
  expect(store.instances).toEqual([]);
  expect(store.prefsFor("work").favoriteModels).toEqual([]);
  store.replaceInstancesFromDaemon([]);
  expect(JSON.parse(localStorage.getItem(PROVIDERS_STORAGE_KEY)!)).toMatchObject({ instances: [], modelPrefs: {} });
});
