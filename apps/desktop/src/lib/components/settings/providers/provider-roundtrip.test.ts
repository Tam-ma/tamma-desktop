import { afterEach, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import AccountFolder from "./AccountFolder.svelte";
import { normalizeSignIns, signInsFor, sameHome, chosenHome, firstUnused, usedByOther } from "./existingSignIns.svelte";
import { ALL_CLI_DRIVERS, canonicalDriverKind, getDriverMeta, registryDrivers, registryLabel, isSupportedCliDriver } from "./providerDriverMeta";
import { normalizeDetection, normalizeProviderInstance } from "./providerStatus";
import { ProviderSettingsStore, PROVIDERS_STORAGE_KEY, parseNormalFolders } from "./providerStore.svelte";

afterEach(() => {
  cleanup();
  localStorage.removeItem(PROVIDERS_STORAGE_KEY);
});

it.each(ALL_CLI_DRIVERS)("restores a $label account with the right tool and model preferences", (driver) => {
  const instance = normalizeProviderInstance({
    instance_id: "build", driver: driver.driverKind, models: ["large", "small"], default_model: "large",
    account_home: { custom: "/profiles/build" }, environment: [{ name: "CUSTOM_FLAG", value: "ephemeral" }],
  })!;
  const store = new ProviderSettingsStore(localStorage);
  store.replaceInstancesFromDaemon([instance]);
  store.updateModelPrefs("build", { favoriteModels: ["small"] });
  store.updateModelPrefs("build", { hiddenModels: ["large"] });
  const restored = new ProviderSettingsStore(localStorage);
  expect(restored.instances).toEqual([{ ...instance, environment: undefined }]);
  expect(localStorage.getItem(PROVIDERS_STORAGE_KEY)).not.toContain("CUSTOM_FLAG");
  expect(restored.prefsFor("build")).toMatchObject({ hiddenModels: ["large"], favoriteModels: ["small"] });
  expect(getDriverMeta(restored.instances[0]!.driver)?.defaultBinary).toBe(driver.defaultBinary);
  restored.removeInstanceLocal("build");
  const next = new ProviderSettingsStore(localStorage);
  expect(next.instances).toEqual([]);
  expect(next.prefsFor("build").favoriteModels).toEqual([]);
});

it("keeps successful probes window-local and associates them with the probed driver and account", () => {
  const store = new ProviderSettingsStore(localStorage);
  const det = normalizeDetection({ driver: "claude", installed: true, version: "1.2" })!;
  store.setInstanceDetection("build", det);
  store.setDriverDetection(det.driver, det);
  expect(store.detectionsByDriver["claudeAgent"]?.version).toBe("1.2");
  expect(store.detectionsByInstance["build"]?.installed).toBe(true);
  store.save();
  expect(new ProviderSettingsStore(localStorage).detectionsByInstance).toEqual({});
});

// BUG: the persistence reader omits the daemon's profile variable and folder source.
it.fails("keeps the origin of a redirected normal folder when reopening settings offline", () => {
  const instance = normalizeProviderInstance({
    instance_id: "build", driver: "codex", profile_env: "CODEX_HOME",
    account_folder: "/profiles/build", account_folder_source: "XDG_CONFIG_HOME",
  })!;
  new ProviderSettingsStore(localStorage).replaceInstancesFromDaemon([instance]);
  expect(new ProviderSettingsStore(localStorage).instances[0]).toMatchObject({
    profileEnvVar: "CODEX_HOME", accountFolderSource: "XDG_CONFIG_HOME",
  });
});

it("makes valid registry entries available to offline account and tool labels", () => {
  const entries = registryDrivers([
    null, { id: "Invalid", name: "Invalid" }, { id: "audit-demo", name: "Example tool", binary: "example" },
  ]);
  expect(entries.map((d) => d.driverKind)).toEqual(["acpRegistry:audit-demo"]);
  expect(registryLabel("audit-demo")).toBe("Example tool");
  expect(normalizeProviderInstance({ instance_id: "build", driver: entries[0]!.driverKind })?.displayName).toBe("Example tool");
  expect(registryLabel("acpRegistry:missing-driver")).toBe("missing driver");
  expect(canonicalDriverKind(" claude ")).toBe("claudeAgent");
  expect(isSupportedCliDriver("acpRegistry:Invalid")).toBe(false);
  expect(registryDrivers(null)).toEqual([]);
});

it("offers only compatible sign-ins, disables claimed accounts and switches to a separate folder", async () => {
  const raw = [
    { variable: "HOME_DIR", account_home: "system", used_by: { instance_id: "BUILD" } },
    { variable: "HOME_DIR", account_home: { custom: "/profiles/dev" }, driver: "codex" },
    { variable: "HOME_DIR", account_home: "system", driver: "another" },
    { variable: "OTHER", account_home: "system" },
    { variable: "HOME_DIR", account_home: "isolated" }, {}, null,
  ];
  const all = normalizeSignIns({ sign_ins: raw });
  expect(all).toHaveLength(4);
  const options = signInsFor(all, "codex", "HOME_DIR");
  expect(options).toHaveLength(2);
  const available = firstUnused(options)!;
  expect(available.folder).toBe("/profiles/dev");
  expect(usedByOther(options[0]!, "build")).toBe(false);
  expect(sameHome(undefined, "system")).toBe(true);
  expect(chosenHome({ custom: " /profiles/dev/ " }, "/profiles/dev")).toBe("system");
  expect(signInsFor(all, "codex", null)).toEqual([]);
  const folders = parseNormalFolders({ codex: { folder: "/profiles/normal", source: "HOME_DIR" }, junk: {} });
  render(AccountFolder, { props: { custom: true, normalFolder: folders["codex"]!, signIns: options, home: available.home } });
  expect(screen.getByTestId("sign-in-existing-0")).toBeDisabled();
  expect(screen.getByTestId("sign-in-existing-1")).toBeChecked();
  await fireEvent.click(screen.getByTestId("sign-in-separate"));
  expect(screen.getByTestId("sign-in-separate")).toBeChecked();
  await fireEvent.click(screen.getByTestId("sign-in-other"));
  expect(screen.getByRole("textbox")).toHaveValue("");
  expect(screen.getByRole("option", { name: /profiles\/normal/ })).toHaveTextContent("HOME_DIR");
});
