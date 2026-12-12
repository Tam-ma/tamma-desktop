import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { daemon } from "../../../stores/daemon.svelte";
import AddProviderInstanceDialog from "./AddProviderInstanceDialog.svelte";
import { providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

beforeEach(() => {
  providerSettingsStore.instances = [];
  providerSettingsStore.detectionsByInstance = {};
  providerSettingsStore.detectionsByDriver = {};
  vi.mocked(invoke).mockReset();
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

async function choosePi() {
  const pi = screen.getByTestId("wizard-driver-pi");
  await fireEvent.click(pi);
  expect(pi).toHaveAttribute("aria-checked", "true");
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  return screen.findByTestId("provider-binary-choose");
}

function wizard() {
  const created = vi.fn();
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command !== "daemon_call" || !("op" in args)) return [];
    const op = args.op;
    switch (op.op) {
      case "provider_detect": return { driver: op.driver, binary_name: op.driver, installed: !!op.binary,
        binary_path: op.binary ?? null, version: op.binary ? "1.2.3" : null,
        app_installed: true, other_app_copy: !!op.binary, searched: ["/sample/tools"], auth_state: "authenticated" };
      case "provider_acp_agents": throw new Error("Registry unavailable");
      case "provider_signins_detect": return { sign_ins: [] };
      case "provider_account_register": return { instance_id: op.instance_id, driver: op.driver, display_name: op.display_name,
        config: { binary: op.binary }, enabled: true };
      default: return {};
    }
  });
  render(AddProviderInstanceDialog, { open: true, existingIds: new Set(["taken"]), onCreated: created });
  return created;
}

it("keeps the setup draft after canceling or failing to choose a binary, then probes the chosen file", async () => {
  wizard();
  const choose = await choosePi();
  // The short not-found message and "Choose the file…", never the folders Tamma looked in.
  expect(screen.getByTestId("provider-tool-not-found")).not.toHaveTextContent("/sample/tools");
  vi.mocked(invoke).mockResolvedValueOnce(null).mockRejectedValueOnce(new Error("Picker unavailable")).mockResolvedValueOnce("/alternate/pi");
  await fireEvent.click(choose);
  expect(screen.getByTestId("wizard-binary-input")).toHaveValue("");
  await fireEvent.click(choose);
  expect(await screen.findByText("Picker unavailable")).toBeInTheDocument();
  await fireEvent.click(choose);
  expect(await screen.findByText(/Pi detected.*1\.2\.3/i)).toBeInTheDocument();
  expect(screen.getByTestId("wizard-other-app-copy")).toBeInTheDocument();
  expect(screen.getByTestId("wizard-binary-input")).toHaveValue("/alternate/pi");
  expect(screen.queryByText("Picker unavailable")).toBeNull();
});

it("checks the typed binary and saves its validated instance ID and label for sign-in", async () => {
  const created = wizard();
  await choosePi();
  await fireEvent.input(screen.getByTestId("wizard-binary-input"), { target: { value: "/alternate/pi" } });
  await fireEvent.click(screen.getByTestId("wizard-detect-btn"));
  expect(await screen.findByText(/Pi detected.*1\.2\.3/i)).toBeInTheDocument();
  await fireEvent.input(screen.getByTestId("wizard-display-name"), { target: { value: "Project tool" } });
  const id = screen.getByTestId("wizard-instance-id");
  await fireEvent.input(id, { target: { value: "taken" } });
  expect(screen.getByTestId("wizard-create-btn")).toBeDisabled();
  expect(screen.getByText(/already exists/)).toBeInTheDocument();
  await fireEvent.input(id, { target: { value: "project-pi" } });
  await fireEvent.click(screen.getByTestId("wizard-create-btn"));
  expect(await screen.findByTestId("wizard-panel-signin")).toHaveTextContent("Project tool");
  await waitFor(() => expect(created).toHaveBeenCalledWith(expect.objectContaining({
    instanceId: "project-pi", displayName: "Project tool", driver: "pi", binaryPath: "/alternate/pi",
  }), null));
});

it("shows app-only CLI status on step 0 and open-folder detail in ToolNotFound", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command !== "daemon_call" || !("op" in args)) return [];
    const op = args.op;
    switch (op.op) {
      case "provider_detect":
        if (op.driver === "antigravity") {
          return {
            driver: "antigravity",
            binary_name: "agy",
            installed: false,
            app_installed: true,
            auth_state: "unknown",
            auth_detail: "The desktop app is installed, but not its command-line tool `agy`.",
          };
        }
        return {
          driver: op.driver,
          binary_name: op.driver === "claudeAgent" ? "claude" : op.driver,
          installed: false,
          app_installed: false,
          auth_state: "unknown",
          auth_detail: "`claude` is at E:\\MEYWD\\Roaming\\fnm\\claude.cmd, in a folder other accounts on this computer can change, so Tamma doesn't run it from there.",
        };
      case "provider_acp_agents": return { agents: [] };
      case "provider_signins_detect": return { sign_ins: [] };
      default: return {};
    }
  });
  render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: vi.fn() });
  const agyCard = await screen.findByTestId("wizard-driver-antigravity");
  await waitFor(() => expect(agyCard).toHaveTextContent(/agy/i));
  expect(screen.getByTestId("wizard-driver-app-only")).toBeVisible();

  await fireEvent.click(screen.getByTestId("wizard-driver-claudeAgent"));
  await fireEvent.click(screen.getByTestId("wizard-next-btn"));
  const detail = await screen.findByTestId("provider-not-found-detail");
  expect(detail).toHaveTextContent("E:\\MEYWD\\Roaming\\fnm\\claude.cmd");
});
