import { ui } from "../../stores/ui.svelte";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { cloneConfig, fromToml, presetConfig } from "../../config/studio";
import { initialDaemonState } from "../../stores/reducer";
import { daemon } from "../../stores/daemon.svelte";
import ConfigStudio from "./ConfigStudio.svelte";
import PreferencesView from "../prefs/PreferencesView.svelte";
import SettingsAskBox from "../settings/SettingsAskBox.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
it("carries approval and fallback edits across settings pages and applies and undoes the same configuration", async () => {
  Object.assign(daemon.state, initialDaemonState());
  const original = presetConfig("balanced-75");
  daemon.state.config = cloneConfig(original);
  daemon.state.autonomy = original.autonomy;
  daemon.connection.phase = "connected";
  vi.spyOn(daemon, "loadStudio").mockResolvedValue(undefined);
  vi.spyOn(daemon, "call").mockResolvedValue({ revision: 8, automatic: true, chain: { entries: [] } });
  const apply = vi.spyOn(daemon, "applyConfig").mockImplementation(async (config) => {
    daemon.state.config = cloneConfig(config);
    daemon.state.autonomy = config.autonomy;
  });
  const view = render(ConfigStudio, { page: "approvals" });
  await fireEvent.click(screen.getByTestId("config-approvals-more"));
  await fireEvent.click(screen.getByTestId("config-approvals-fewer"));
  await fireEvent.click(screen.getByTestId("config-human-on-breaking"));
  await view.rerender({ page: "fallback" });
  await fireEvent.click(screen.getByTestId("config-switch-within-tier"));
  await fireEvent.click(screen.getByTestId("config-return-on-recovery"));
  await fireEvent.input(screen.getByTestId("config-failover-at"), { target: { value: "63" } });
  await view.rerender({ page: "file" });
  const toml = (screen.getByTestId("config-toml") as HTMLTextAreaElement).value;
  const expected = fromToml(toml).config!;
  expect(expected).toMatchObject({
    switching: {
      failoverAtPct: 63,
      autoWithinTier: !original.switching.autoWithinTier,
      autoReturnOnRecovery: !original.switching.autoReturnOnRecovery,
    },
    review: { humanOnBreaking: !original.review.humanOnBreaking },
  });
  const save = screen.getByTestId("config-apply");
  await waitFor(() => expect(save).toBeEnabled());
  await fireEvent.click(save);
  expect(apply).toHaveBeenCalledWith(expected, 8, toml);
  expect(daemon.state.config.switching.failoverAtPct).toBe(63);
  await fireEvent.click(screen.getByTestId("config-undo"));
  expect(daemon.state.config).toEqual(original);
  expect(screen.getByTestId("config-undo")).toBeDisabled();
});

it("passes the trimmed settings question to project chat and retains its reply or transport error", async () => {
  // The former Ask Tamma page is the "Describe a change…" box at the top of every Settings page.
  daemon.connection.phase = "idle";
  daemon.state.activeProjectId = "repo";
  const send = vi
    .spyOn(daemon, "sendOrc")
    .mockResolvedValueOnce("Use separate roles.")
    .mockRejectedValue(new Error("unavailable"));
  render(SettingsAskBox);
  const ask = screen.getByTestId("settings-ask-submit");
  expect(ask).toBeDisabled();
  await fireEvent.input(screen.getByTestId("settings-ask-input"), {
    target: { value: "  How should I route reviews?  " },
  });
  await fireEvent.click(ask);
  expect(send).toHaveBeenCalledWith("Help me configure my desktop settings. How should I route reviews?");
  expect(await screen.findByText("Use separate roles.")).toBeVisible();
  await fireEvent.input(screen.getByTestId("settings-ask-input"), { target: { value: "And tests?" } });
  await fireEvent.click(ask);
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.queryByText("Use separate roles.")).toBeNull();
});

it("restores the breaking-change gate when Reset is pressed on the Approvals page", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  const original = presetConfig("balanced-75");
  daemon.state.config = original;
  daemon.state.autonomy = original.autonomy;
  render(ConfigStudio, { page: "approvals" });
  const gate = screen.getByTestId("config-human-on-breaking");
  await fireEvent.click(gate);
  expect(gate).toHaveAttribute("aria-checked", String(!original.review.humanOnBreaking));
  await fireEvent.click(screen.getByTestId("config-reset-review"));
  expect(gate).toHaveAttribute("aria-checked", String(original.review.humanOnBreaking));
});

it("regenerates a malformed document from the visual draft and carries its value across editor pages", async () => {
  // The configuration-file page is the text editor; Approvals is the visual one. One draft serves both.
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  const original = presetConfig("balanced-75");
  daemon.state.config = cloneConfig(original);
  const { rerender } = render(ConfigStudio, { page: "approvals" });
  await fireEvent.click(screen.getByTestId("config-human-on-breaking"));
  await rerender({ page: "file" });
  const editor = await screen.findByTestId<HTMLTextAreaElement>("config-toml");
  await waitFor(() => expect(fromToml(editor.value).config?.review.humanOnBreaking).toBe(!original.review.humanOnBreaking));
  await fireEvent.input(editor, { target: { value: "[broken" } });
  expect(editor).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByTestId("toml-issues")).toBeVisible();
  await fireEvent.click(screen.getByTestId("config-toml-regenerate"));
  expect(editor).toHaveAttribute("aria-invalid", "false");
  expect(fromToml(editor.value).config?.review.humanOnBreaking).toBe(!original.review.humanOnBreaking);
  await rerender({ page: "approvals" });
  await waitFor(() =>
    expect(screen.getByTestId("config-human-on-breaking")).toHaveAttribute("aria-checked", String(!original.review.humanOnBreaking)),
  );
});

it("shows the live order and updates the selected account for the simulated task", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  vi.spyOn(daemon, "loadStudio").mockResolvedValue(undefined);
  const calls = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "routing_order_get")
      return {
        revision: 12,
        automatic: false,
        chain: { entries: [{ instance_id: "team", model: "model-A" }, { instance_id: "backup" }] },
      };
    if (op.op === "routing_simulate")
      return { selected: { instance_id: op.role === "reviewer" ? "backup" : "team" } };
    return {};
  });
  render(ConfigStudio, { page: "fallback" });
  expect(await screen.findByText("team · model-A")).toBeVisible();
  await waitFor(() => expect(screen.getByTestId("sim-result")).toHaveTextContent("team"));
  await fireEvent.change(screen.getByTestId("config-sim-task"), { target: { value: "review" } });
  await waitFor(() => expect(screen.getByTestId("sim-result")).toHaveTextContent("backup"));
  expect(calls).toHaveBeenCalledWith({ op: "routing_simulate", role: "reviewer" });
});

it("shows the invalid task's name in the visual editor and persists the inspector setting", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  daemon.state.config = cloneConfig(presetConfig("balanced-75"));
  daemon.state.config.tasks.coding = [];
  render(ConfigStudio, { page: "approvals" });
  expect(screen.getByText(/coding needs at least one model/)).toBeVisible();
  expect(screen.getByTestId("config-apply")).toBeDisabled();
  cleanup();
  // The side panel switch has one home: Appearance → Window & panels.
  const prior = ui.autoOpen;
  try {
    render(PreferencesView, { page: "window" });
    const switcher = screen.getByTestId("toggle-auto-open");
    await fireEvent.click(switcher);
    expect(ui.autoOpen).toBe(!prior);
    expect(switcher).toHaveAttribute("aria-checked", String(!prior));
  } finally {
    ui.setAutoOpen(prior);
  }
});

it("explains a rejected routing read after a provider event and hides the previous selection", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.dcb = [
    {
      seq: "1",
      event_id: "first",
      type: "PROVIDER.ACCOUNT.CHANGED",
      schema_version: 1,
      recorded_at: "2026-01-01T00:00:00Z",
      correlation_id: "test",
      payload: null,
      tags: [],
    },
  ];
  vi.spyOn(daemon, "loadStudio").mockResolvedValue(undefined);
  vi.spyOn(daemon, "call").mockRejectedValue("Saved order unavailable");
  render(ConfigStudio, { page: "fallback" });
  expect(await screen.findByText(/Saved order unavailable/)).toBeVisible();
  expect(screen.queryByTestId("sim-result")).toBeNull();
});
