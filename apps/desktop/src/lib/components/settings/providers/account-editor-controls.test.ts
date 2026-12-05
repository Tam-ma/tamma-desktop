import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { daemon } from "../../../stores/daemon.svelte";
import { initialDaemonState } from "../../../stores/reducer";
import ProvidersSettingsPanel from "../ProvidersSettingsPanel.svelte";
import { providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => false }));

function open() {
  const row = { instance_id: "docs", driver: "codex", display_name: "Docs", models: ["small", "large"], default_model: "small",
    enabled: true, discovered_at_ms: 1000, generation: 1, binary_path: "/fixtures/old" };
  let refused = false;
  let present = true;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    switch (op.op) {
      case "provider_account_list": return { instances: present ? [{ ...row }] : [] };
      case "provider_detect": return { driver: "codex", binary_name: "codex", installed: false, auth_state: "required" };
      case "provider_account_update":
      case "provider_account_remove":
        if (op.instance_id !== row.instance_id || op.expected_generation !== row.generation) throw new Error("Wrong account revision");
        if (refused) throw new Error("Save unavailable");
        if (op.op === "provider_account_remove") { present = false; return {}; }
        if (op.binary !== undefined) row.binary_path = op.binary;
        if (op.enabled !== undefined) row.enabled = op.enabled;
        if (op.default_model !== undefined) {
          row.default_model = op.default_model;
          if (!row.models.includes(op.default_model)) row.models.push(op.default_model);
        }
        row.generation++;
        return structuredClone(row);
      default: return {};
    }
  });
  render(ProvidersSettingsPanel);
  return { row, refuse: (value: boolean) => { refused = value; } };
}

beforeEach(() => {
  localStorage.clear();
  providerSettingsStore.load();
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  vi.mocked(invoke).mockReset();
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

it("keeps the saved binary when the picker is cancelled or its update is refused, and restores auto-detection on reset", async () => {
  const account = open();
  const choose = await screen.findByTestId("provider-binary-choose");
  const input = screen.getByTestId("provider-binary-input");
  vi.mocked(invoke).mockResolvedValueOnce(null);
  await fireEvent.click(choose);
  expect(input).toHaveValue("/fixtures/old");
  account.refuse(true);
  vi.mocked(invoke).mockResolvedValueOnce("/fixtures/new");
  await fireEvent.click(choose);
  expect(await screen.findByRole("alert")).toHaveTextContent("Save unavailable");
  expect(input).toHaveValue("/fixtures/old");
  account.refuse(false);
  vi.mocked(invoke).mockResolvedValueOnce("/fixtures/new");
  await fireEvent.click(choose);
  await waitFor(() => expect(input).toHaveValue("/fixtures/new"));
  expect(account.row.binary_path).toBe("/fixtures/new");
  await fireEvent.click(screen.getByTestId("provider-binary-reset-docs"));
  await waitFor(() => expect(input).toHaveValue(""));
  expect(account.row.binary_path).toBe("");
});

it("displays a picker rejection and accepts the typed binary on form submission", async () => {
  const account = open();
  const choose = await screen.findByTestId("provider-binary-choose");
  vi.mocked(invoke).mockRejectedValueOnce(new Error("Picker unavailable"));
  await fireEvent.click(choose);
  expect(await screen.findByRole("alert")).toHaveTextContent("Picker unavailable");
  const input = screen.getByTestId("provider-binary-input");
  await fireEvent.input(input, { target: { value: " /fixtures/typed " } });
  await fireEvent.click(screen.getByTestId("provider-binary-save"));
  await waitFor(() => expect(account.row.binary_path).toBe("/fixtures/typed"));
  expect(input).toHaveValue("/fixtures/typed");
});

it("keeps a refused custom default model available for retry and shows the saved model in the selector", async () => {
  const account = open();
  const select = await screen.findByTestId("provider-default-model-docs");
  await fireEvent.change(select, { target: { value: "#add" } });
  const input = screen.getByTestId("provider-add-model-input-docs");
  await fireEvent.input(input, { target: { value: " new-model " } });
  account.refuse(true);
  await fireEvent.click(screen.getByTestId("provider-add-model-save-docs"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Save unavailable");
  expect(account.row.default_model).toBe("small");
  expect(input).toHaveValue(" new-model ");
  account.refuse(false);
  await fireEvent.click(screen.getByTestId("provider-add-model-save-docs"));
  await waitFor(() => expect(select).toHaveValue("new-model"));
  expect(account.row.default_model).toBe("new-model");
  expect(screen.queryByTestId("provider-add-model-input-docs")).toBeNull();
});

it("keeps a provider enabled after a rejected toggle and keeps its editor after a rejected removal", async () => {
  const account = open();
  const toggle = await screen.findByTestId("provider-editor-enable-toggle");
  account.refuse(true);
  await fireEvent.click(toggle);
  expect(await screen.findByRole("alert")).toHaveTextContent("Save unavailable");
  expect(toggle).toHaveAttribute("aria-checked", "true");
  await fireEvent.click(screen.getByTestId("provider-remove-btn"));
  await fireEvent.click(screen.getByTestId("provider-remove-cancel-docs"));
  expect(screen.queryByTestId("provider-confirm-remove")).toBeNull();
  await fireEvent.click(screen.getByTestId("provider-remove-btn"));
  await fireEvent.click(screen.getByTestId("provider-confirm-remove"));
  expect(screen.getByRole("alert")).toHaveTextContent("Save unavailable");
  expect(screen.getByTestId("provider-select-docs")).toBeVisible();
  account.refuse(false);
  await fireEvent.click(screen.getByTestId("provider-confirm-remove"));
  await waitFor(() => expect(screen.queryByTestId("provider-select-docs")).toBeNull());
  expect(providerSettingsStore.instances).toEqual([]);
});

it.each([new Error("No browser available"), "Open refused"])("reports a refused install-docs handoff and clears it when retry succeeds", async failure => {
  open();
  const button = await screen.findByTestId("provider-install-docs");
  const urls: string[] = [];
  const external = await import("../../../shell/open-external");
  vi.spyOn(external, "openExternal").mockImplementation(async url => {
    urls.push(url);
    if (urls.length === 1) throw failure;
    return null;
  });
  await fireEvent.click(button);
  const message = failure instanceof Error ? failure.message : failure;
  expect(await screen.findByText(message)).toBeVisible();
  await fireEvent.click(button);
  expect(screen.queryByText(message)).toBeNull();
  expect(urls).toEqual(["https://github.com/openai/codex", "https://github.com/openai/codex"]);
});

it("keeps favorites in account preferences as the user adds and removes models in the account editor", async () => {
  open();
  await fireEvent.click(await screen.findByTestId("provider-tab-models"));
  const favorite = await screen.findByTestId("provider-model-favorite-small");
  await fireEvent.click(favorite);
  expect(providerSettingsStore.prefsFor("docs").favoriteModels).toEqual(["small"]);
  await fireEvent.click(screen.getByTestId("provider-model-favorite-large"));
  await fireEvent.click(favorite);
  providerSettingsStore.load();
  expect(providerSettingsStore.prefsFor("docs").favoriteModels).toEqual(["large"]);
});
