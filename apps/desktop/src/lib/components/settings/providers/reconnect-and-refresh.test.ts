import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { initialDaemonState } from "../../../stores/reducer";
import ProvidersSettingsPanel from "../ProvidersSettingsPanel.svelte";
import { providerSettingsStore } from "./providerStore.svelte";
import { TOOLS_REFRESHED_EVENT } from "./toolRefresh";

beforeEach(() => {
  localStorage.clear();
  providerSettingsStore.load();
  daemon.state = initialDaemonState();
  daemon.connection.source = "tammad";
  daemon.connection.phase = "connected";
});

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

it("locks the reconnect control while waiting, then shows the recovered accounts", async () => {
  daemon.state.live = { state: "disconnected", daemon: null, reason: "daemon stopped" };
  let resume!: () => void;
  vi.spyOn(daemon, "reconnect").mockImplementation(async () => {
    await new Promise<void>(resolve => { resume = resolve; });
    daemon.state.live = { state: "connected", daemon: null, reason: null };
  });
  vi.spyOn(daemon, "request").mockImplementation(async (_name, args) => {
    if ("op" in args && args.op.op === "provider_account_list") return {
      accounts: [{ instance_id: "restored", driver: "codex", display_name: "Recovered account", models: [] }],
    };
    return {};
  });
  render(ProvidersSettingsPanel);
  const reconnect = screen.getByTestId("providers-reconnect");
  await fireEvent.click(reconnect);
  expect(reconnect).toBeDisabled();
  expect(reconnect).toHaveTextContent("Connecting");
  resume();
  expect(await screen.findByTestId("provider-select-restored")).toHaveTextContent("Recovered account");
  expect(screen.queryByTestId("providers-daemon-offline")).toBeNull();
});

it("reloads the account list on tool refresh and applies its switch to the selected account", async () => {
  let enabled = true;
  let label = "Original";
  const rows = () => [
    { instance_id: "first", driver: "codex", display_name: "A", enabled: true, generation: 2 },
    { instance_id: "second", driver: "claude", display_name: label, enabled, generation: 8 },
  ];
  vi.spyOn(daemon, "request").mockImplementation(async (_name, args) => {
    if (!("op" in args)) return {};
    const op = args.op;
    if (op.op === "provider_account_list") return rows();
    if (op.op === "provider_account_update" && op.instance_id === "second" && op.expected_generation === 8) {
      enabled = op.enabled ?? enabled;
      // Older services send an empty receipt. The UI must fetch the updated list.
      return {};
    }
    return {};
  });
  render(ProvidersSettingsPanel);
  await fireEvent.click(await screen.findByTestId("provider-select-second"));
  expect(screen.getByTestId("provider-editor-second")).toBeInTheDocument();
  label = "Renamed by host";
  await fireEvent(window, new Event(TOOLS_REFRESHED_EVENT));
  await waitFor(() => expect(screen.getByTestId("provider-select-second")).toHaveTextContent(label));
  await fireEvent.click(screen.getByTestId("provider-enable-toggle-second"));
  await waitFor(() => expect(screen.getByTestId("provider-editor-enable-toggle")).toHaveAttribute("aria-checked", "false"));
  expect(screen.getByTestId("provider-enable-toggle-first")).toHaveAttribute("aria-checked", "true");
});
