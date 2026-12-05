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

it("saves model visibility and ordering across a settings reload", async () => {
  open();
  await fireEvent.click(await screen.findByTestId("provider-tab-models"));
  const order = () => [...screen.getAllByRole("switch")].filter(el => el.dataset["testid"]?.startsWith("provider-model-visible-")).map(el => el.dataset["testid"]!.replace("provider-model-visible-", ""));
  const [first, second] = order();
  expect(order()).toHaveLength(2);
  await fireEvent.click(screen.getByTestId("provider-model-down-" + first));
  expect(order()).toEqual([second, first]);
  await fireEvent.click(screen.getByTestId("provider-model-visible-" + second));
  expect(screen.getByTestId("provider-model-visible-" + second)).toHaveAttribute("aria-checked", "false");
  providerSettingsStore.load();
  expect(providerSettingsStore.prefsFor("docs")).toMatchObject({ hiddenModels: [second], modelOrder: [second, first] });
  await fireEvent.click(screen.getByTestId("provider-model-visible-" + second));
  expect(providerSettingsStore.prefsFor("docs").hiddenModels).toEqual([]);
});

it("updates the relative age of the latest tool check while the settings page stays open", async () => {
  vi.useFakeTimers({ now: new Date(2026, 3, 1, 12) });
  try {
    open();
    await vi.advanceTimersByTimeAsync(0);
    expect(screen.getByTestId("providers-checked-at")).toHaveTextContent("Checked just now");
    await vi.advanceTimersByTimeAsync(30000);
    expect(screen.getByTestId("providers-checked-at")).toHaveTextContent("Checked 30s ago");
    await vi.advanceTimersByTimeAsync(30000);
    expect(screen.getByTestId("providers-checked-at")).toHaveTextContent("Checked 1m ago");
  } finally { vi.useRealTimers(); }
});

it("refreshes the selected account's detection and shows custom models returned with its catalog", async () => {
  let installed = false;
  let custom: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "provider_account_list") return { instances: [{ instance_id: "work", driver: "codex", display_name: "Work",
      models: ["one", "local"], custom_models: custom, enabled: true, generation: 2 }] };
    if (args.op.op === "provider_detect") return { driver: "codex", installed, binary_name: "codex", version: installed ? "2.1" : null };
    return {};
  });
  render(ProvidersSettingsPanel);
  expect(await screen.findByTestId("provider-binary-not-found")).toBeVisible();
  installed = true;
  await fireEvent.click(screen.getByTestId("provider-detect-btn"));
  await waitFor(() => expect(screen.queryByTestId("provider-binary-not-found")).toBeNull());
  expect(providerSettingsStore.detectionsByInstance["work"]).toMatchObject({ installed: true, version: "2.1" });
  custom = ["local", "retired"];
  daemon.state.dcb = [{ type: "PROVIDER.ACCOUNT.MODELS_REFRESHED", seq: "1", event_id: "new", payload: {},
    tags: [], correlation_id: "", recorded_at: "2026-01-01T00:00:00Z", schema_version: 1 }];
  await waitFor(() => expect(providerSettingsStore.instances[0]?.customModels).toEqual(["local"]));
  await fireEvent.click(screen.getByTestId("provider-tab-models"));
  expect(screen.getByTestId("provider-model-remove-local")).toBeVisible();
  expect(screen.queryByTestId("provider-model-remove-retired")).toBeNull();
});

it("rereads an isolated account after sign-out and shows a different app copy in its binary settings", async () => {
  let authenticated = true;
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) return [];
    const op = args.op;
    if (op.op === "provider_account_list") return { instances: [{
      instance_id: "office", driver: "antigravity", account_home: "isolated", display_name: authenticated ? "Linked account" : "Available account",
      enabled: true, generation: authenticated ? 2 : 3, models: ["build"], discovered_at_ms: 100, discovery_error: "Catalog refresh pending",
    }] };
    if (op.op === "provider_detect") return { driver: op.driver, binary_name: "agy", installed: true, other_app_copy: true,
      auth_state: authenticated ? "authenticated" : "required" };
    if (op.op === "provider_account_signout") {
      if (op.instance_id !== "office" || op.expected_generation !== 2) throw new Error("Account changed");
      authenticated = false;
    }
    return {};
  });
  render(ProvidersSettingsPanel);
  await fireEvent.click(await screen.findByTestId("provider-signout-btn"));
  await waitFor(() => expect(screen.getByTestId("provider-select-office")).toHaveTextContent("Available account"));
  expect(screen.queryByTestId("provider-signout-btn")).toBeNull();
  expect(screen.getByTestId("provider-other-app-copy")).toBeVisible();
  expect(screen.getByText(/Catalog refresh pending/)).toBeVisible();
});

// BUG: hiding a favorite leaves its visibility switch on, so the next click cannot restore it.
it.fails("reflects the saved visibility when hiding a favorite and lets the person show it again", async () => {
  open();
  await fireEvent.click(await screen.findByTestId("provider-tab-models"));
  await fireEvent.click(screen.getByTestId("provider-model-favorite-small"));
  const visibility = screen.getByTestId("provider-model-visible-small");
  await fireEvent.click(visibility);
  expect(providerSettingsStore.prefsFor("docs").hiddenModels).toContain("small");
  const afterHiding = visibility.getAttribute("aria-checked");
  await fireEvent.click(visibility);
  expect({ afterHiding, hiddenAfterRestore: providerSettingsStore.prefsFor("docs").hiddenModels }).toEqual({ afterHiding: "false", hiddenAfterRestore: [] });
});
