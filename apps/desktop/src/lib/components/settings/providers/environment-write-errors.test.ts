import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { normalizeProviderInstance } from "./providerStatus";
import { providerSettingsStore } from "./providerStore.svelte";
import ProviderEnvironmentSection from "./ProviderEnvironmentSection.svelte";

const record = { instance_id: "office", driver: "codex", environment: [{ name: "PROJECT_MODE", secret: false, value: "old" }] };
afterEach(() => { cleanup(); vi.restoreAllMocks(); });
const input = (id: string, value: string) => fireEvent.input(screen.getByTestId(id), { target: { value } });

it.each([new Error("Host unavailable"), "Host unavailable"])("keeps an environment edit available until the host confirms it", async reason => {
  const instance = normalizeProviderInstance(record)!;
  const req = vi.spyOn(daemon, "request").mockRejectedValueOnce(reason)
    .mockResolvedValueOnce({ ...record, environment: [{ name: "PROJECT_MODE", secret: false, value: "docs" }] });
  render(ProviderEnvironmentSection, { instance });
  await input("account-env-input-PROJECT_MODE", "docs");
  await fireEvent.click(screen.getByTestId("account-env-save-PROJECT_MODE"));
  expect(screen.getByRole("alert")).toHaveTextContent("Host unavailable");
  expect(screen.getByTestId("account-env-input-PROJECT_MODE")).toHaveValue("docs");
  await fireEvent.click(screen.getByTestId("account-env-save-PROJECT_MODE"));
  expect(req).toHaveBeenLastCalledWith("daemon_call", { op: { op: "provider_account_env_set", instance_id: "office", name: "PROJECT_MODE", value: "docs", secret: false } });
  expect(providerSettingsStore.instances.find(i => i.instanceId === "office")?.environment).toEqual([{ name: "PROJECT_MODE", secret: false, value: "docs" }]);
});

it("refuses a malformed variable name while preserving its draft for correction", async () => {
  const req = vi.spyOn(daemon, "request");
  render(ProviderEnvironmentSection, { instance: normalizeProviderInstance(record)! });
  await input("account-env-new-name", "two words");
  await input("account-env-new-value", "sample");
  await fireEvent.submit(screen.getByTestId("account-env-add"));
  expect(screen.getByRole("alert")).toBeVisible();
  expect(req).not.toHaveBeenCalled();
  expect(screen.getByTestId("account-env-new-name")).toHaveValue("two words");
});
