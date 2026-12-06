import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { initialDaemonState } from "../../../stores/reducer";
import ProvidersSettingsPanel from "../ProvidersSettingsPanel.svelte";
import { providerSettingsStore } from "./providerStore.svelte";

function setup() {
  let row = { instance_id: "work", driver: "codex", display_name: "Work", models: ["alpha"], custom_models: [] as string[],
    generation: 1, enabled: true, discovered_at_ms: 100, accent_color: "" };
  let failure = "";
  const read = () => structuredClone(row);
  vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args)) return {};
    const op = args.op;
    switch (op.op) {
      case "provider_account_list": return { instances: [read()] };
      case "provider_models_refresh":
        if (failure) throw new Error(failure);
        row.models = [...row.models, "beta"];
        return { models: [null, " ", ...row.models] };
      case "provider_account_update":
        if (failure) throw new Error(failure);
        if (op.instance_id !== row.instance_id || op.expected_generation !== row.generation) throw new Error("Stale account");
        row = { ...row, display_name: op.display_name ?? row.display_name, accent_color: op.accent_color ?? row.accent_color,
          models: op.models ?? row.models, generation: row.generation + 1 };
        return read();
      default: return {};
    }
  });
  render(ProvidersSettingsPanel);
  return { read, fail: (reason: string) => { failure = reason; } };
}

beforeEach(() => {
  localStorage.clear();
  providerSettingsStore.load();
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

it("reverts blank and rejected names, then persists a trimmed name for the list and editor", async () => {
  const account = setup();
  const name = await screen.findByTestId("provider-display-name-input");
  await fireEvent.input(name, { target: { value: " " } });
  await fireEvent.blur(name);
  expect(name).toHaveValue("Work");
  account.fail("Account changed");
  await fireEvent.input(name, { target: { value: "Other" } });
  await fireEvent.blur(name);
  expect(await screen.findByRole("alert")).toHaveTextContent("Account changed");
  expect(name).toHaveValue("Work");
  account.fail("");
  await fireEvent.input(name, { target: { value: " Release " } });
  await fireEvent.blur(name);
  await waitFor(() => expect(screen.getByTestId("provider-select-work")).toHaveTextContent("Release"));
  expect(account.read().display_name).toBe("Release");
});

it("persists a palette color, a normalized custom color and a cleared color on the selected account", async () => {
  const account = setup();
  const trigger = await screen.findByTestId("provider-accent-trigger");
  await fireEvent.click(trigger);
  const preset = (await screen.findAllByRole("button", { name: /Set accent color #/ }))[0]!;
  const color = preset.getAttribute("aria-label")!.split(" ").at(-1);
  await fireEvent.click(preset);
  expect(account.read().accent_color).toBe(color);
  await fireEvent.click(trigger);
  const field = await screen.findByTestId("provider-accent-hex");
  await fireEvent.input(field, { target: { value: "#xyz" } });
  expect(screen.getByTestId("provider-accent-hex-apply")).toBeDisabled();
  await fireEvent.input(field, { target: { value: "#AABBCC" } });
  await fireEvent.click(screen.getByTestId("provider-accent-hex-apply"));
  expect(account.read().accent_color).toBe("#aabbcc");
  await fireEvent.click(trigger);
  await fireEvent.click(await screen.findByTestId("provider-accent-clear"));
  expect(account.read().accent_color).toBe("");
  expect(trigger).toHaveAccessibleName("Add accent color for Work");
});

it("displays a failed model refresh, then reads the newly discovered choices on retry", async () => {
  const account = setup();
  await fireEvent.click(await screen.findByTestId("provider-tab-models"));
  account.fail("Discovery offline");
  await fireEvent.click(screen.getByTestId("refresh-models-btn"));
  expect(await screen.findByTestId("providers-error")).toHaveTextContent("Discovery offline");
  await fireEvent.click(screen.getByTestId("providers-dismiss-error"));
  expect(screen.queryByTestId("providers-error")).toBeNull();
  account.fail("");
  await fireEvent.click(screen.getByTestId("refresh-models-btn"));
  expect(await screen.findByRole("option", { name: "beta" })).toBeInTheDocument();
  expect(providerSettingsStore.instances[0]?.models).toEqual(["alpha", "beta"]);
});

it("migrates missing local custom models only after the account accepts their write", async () => {
  providerSettingsStore.updateModelPrefs("work", { customModels: ["alpha", "legacy"] });
  const account = setup();
  await screen.findByRole("option", { name: "legacy" });
  expect(account.read().models).toEqual(["alpha", "legacy"]);
  expect(providerSettingsStore.prefsFor("work").customModels).toEqual([]);
});
