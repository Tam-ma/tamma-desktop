import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import AddProviderInstanceDialog from "./AddProviderInstanceDialog.svelte";
import { providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

beforeEach(() => {
  providerSettingsStore.instances = [];
  providerSettingsStore.detectionsByInstance = {};
  providerSettingsStore.detectionsByDriver = {};
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("persists the chosen accent and rechecks the created account when its binary becomes available", async () => {
  let installed = false;
  const saved = vi.fn();
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd === "detect_system_tools") throw new Error("Tool check temporarily unavailable");
    if (!("op" in args)) return [];
    const op = args.op;
    if (op.op === "provider_detect") return { driver: op.driver, binary_name: "pi", installed, auth_state: installed ? "authenticated" : "required" };
    if (op.op === "provider_account_register") return { instance_id: op.instance_id, driver: op.driver, display_name: op.display_name, accent_color: op.accent_color };
    return {};
  });
  render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: saved });
  await fireEvent.click(screen.getByTestId("wizard-show-more"));
  await fireEvent.click(screen.getByTestId("wizard-driver-pi"));
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  await fireEvent.click(screen.getByTestId("provider-accent-trigger"));
  const option = (await screen.findAllByRole("button", { name: /Set accent color #/ }))[0]!;
  const chosen = option.getAttribute("aria-label")!.split(" ").at(-1);
  await fireEvent.click(option);
  await fireEvent.click(screen.getByTestId("wizard-create-btn"));
  await screen.findByTestId("wizard-panel-signin");
  expect(saved).toHaveBeenCalledWith(expect.objectContaining({ accentColor: chosen, driver: "pi" }), null);
  installed = true;
  await fireEvent.click(screen.getByTestId("provider-recheck-btn"));
  await waitFor(() => expect(screen.getByTestId("provider-signin-btn")).toHaveTextContent("Change account"));
});

it("shows an already installed additional driver even if its selected-driver probe is later unavailable", async () => {
  let piDetected = false;
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) return [];
    if (args.op.op === "provider_detect" && args.op.driver === "pi" && !piDetected) {
      piDetected = true;
      return { driver: "pi", binary_name: "pi", installed: true, auth_state: "authenticated" };
    }
    if (args.op.op === "provider_detect") throw new Error("Detection unavailable");
    return {};
  });
  render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: () => {} });
  await fireEvent.click(screen.getByTestId("wizard-show-more"));
  const pi = screen.getByTestId("wizard-driver-pi");
  await waitFor(() => expect(pi).toHaveTextContent("Installed"));
  await fireEvent.click(pi);
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  expect(await screen.findByText("Pi detected")).toBeVisible();
});

it("keeps the binary override available when neither discovery nor the selected-driver probe can provide a result", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue(new Error("Discovery unavailable"));
  render(AddProviderInstanceDialog, { open: true, initialDriver: "pi", existingIds: new Set<string>(), onCreated: () => {} });
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  expect(await screen.findByText("Pi CLI")).toBeVisible();
  expect(screen.getByPlaceholderText("pi")).toBeEnabled();
  expect(screen.getByTestId("wizard-detect-btn")).toBeEnabled();
});

it.each(["npm", "uv"] as const)("keeps the registry install instruction readable after a failed %s prerequisite check", async tool => {
  const install = tool === "npm" ? "npm install guide-agent" : "uv tool install guide-agent";
  const prerequisite = vi.fn(async () => { throw new Error("Cannot check local tools"); });
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd === "detect_system_tools") return prerequisite();
    if (!("op" in args)) return [];
    if (args.op.op === "provider_acp_agents") return [{ id: "guide", name: "Guide", binary: "guide-agent", install }];
    if (args.op.op === "provider_detect") return { driver: args.op.driver, binary_name: "guide-agent", installed: false };
    return [];
  });
  render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: () => {} });
  await screen.findByRole("option", { name: "Guide" });
  await fireEvent.change(screen.getByTestId("add-provider-registry-select"), { target: { value: "acpRegistry:guide" } });
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  await waitFor(() => expect(prerequisite).toHaveBeenCalled());
  expect(screen.getByText(install)).toBeVisible();
  expect(screen.queryByTestId("wizard-missing-prereq")).toBeNull();
  expect(screen.getByTestId("wizard-create-btn")).toBeEnabled();
});
