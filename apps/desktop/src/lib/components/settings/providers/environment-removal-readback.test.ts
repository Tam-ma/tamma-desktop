import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import ProviderEnvironmentSection from "./ProviderEnvironmentSection.svelte";
import { normalizeProviderInstance } from "./providerStatus";
import { providerSettingsStore } from "./providerStore.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("removes a plain value while retaining an unrelated masked credential on the same account", async () => {
  const record = { instance_id: "office", driver: "codex", environment: [
    { name: "LOCAL_MODE", secret: false, value: "docs" }, { name: "LOCAL_SIGN_IN", secret: true },
  ] };
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args) || args.op.op !== "provider_account_env_remove" || args.op.instance_id !== record.instance_id) throw new Error("Unexpected change");
    const { name } = args.op;
    return { ...record, environment: record.environment.filter(row => row.name !== name) };
  });
  const panel = render(ProviderEnvironmentSection, { instance: normalizeProviderInstance(record)! });
  expect(screen.getByTestId("account-env-row-LOCAL_SIGN_IN")).toBeVisible();
  await fireEvent.click(screen.getByTestId("account-env-remove-LOCAL_MODE"));
  const saved = providerSettingsStore.instances.find(row => row.instanceId === record.instance_id)!;
  await panel.rerender({ instance: saved });
  expect(screen.queryByTestId("account-env-row-LOCAL_MODE")).toBeNull();
  expect(screen.getByTestId("account-env-row-LOCAL_SIGN_IN")).toBeVisible();
  expect(saved.environment?.map(row => row.name)).toEqual(["LOCAL_SIGN_IN"]);
});

it("groups additional account variables separately from the driver's built-in fields", () => {
  const instance = normalizeProviderInstance({ instance_id: "glm", driver: "acpRegistry:glm-acp-agent", environment: [
    { name: "ACP_GLM_BASE_URL", value: "https://example.invalid", secret: false },
    { name: "LOCAL_FLAGS", value: "brief", secret: false },
  ] })!;
  render(ProviderEnvironmentSection, { instance });
  const extras = screen.getByTestId("account-env-list");
  expect(extras).toHaveTextContent("Other");
  expect(extras).toContainElement(screen.getByTestId("account-env-input-LOCAL_FLAGS"));
  expect(extras).not.toContainElement(screen.getByTestId("account-env-input-ACP_GLM_BASE_URL"));
});

it("discards the replacement for a masked custom variable when its owner cancels editing", async () => {
  const name = "LOCAL_SESSION";
  const instance = normalizeProviderInstance({ instance_id: "office", driver: "codex", environment: [{ name, secret: true }] })!;
  render(ProviderEnvironmentSection, { instance });
  await fireEvent.click(screen.getByTestId(`account-env-replace-${name}`));
  const field = screen.getByLabelText(new RegExp(name));
  expect(field).toHaveAttribute("type", "password");
  await fireEvent.input(field, { target: { value: "fixture" } });
  await fireEvent.click(screen.getByTestId(`account-env-cancel-${name}`));
  expect(screen.getByTestId(`account-env-set-${name}`)).toBeVisible();
  await fireEvent.click(screen.getByTestId(`account-env-replace-${name}`));
  expect(screen.getByLabelText(new RegExp(name))).toHaveValue("");
  expect(screen.getByTestId(`account-env-save-${name}`)).toBeDisabled();
});
