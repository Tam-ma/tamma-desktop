import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp, SettingsOrder } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import SettingsView from "../settings/SettingsView.svelte";

const EXPECTED_STAGE_LABELS = [
  "Research",
  "Clarity check",
  "Plan",
  "Test plan",
  "Implement",
  "Review",
  "Debug",
  "Chat (Tamma)",
  "Docs",
] as const;

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.choices = [];
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  localStorage.clear();
  ui.load();
  ui.setSettingsSection("providers", "accounts");
}

describe("Settings → Providers → Models for each task", () => {
  beforeEach(() => resetStore());

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("lists every workflow stage in plain English and saves chosen Research and Clarity check models to researcher and analyst", async () => {
    const sentRoutingSets: Extract<DaemonOp, { op: "routing_order_set" }>[] = [];
    let savedOrders: SettingsOrder[] = [];
    let savedStudio: unknown = null;
    let revision = 0;
    let generation = 1;

    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return {} as never;
      const op = (args as { op: DaemonOp }).op;
      switch (op.op) {
        case "config_resolve":
          return {
            generation,
            studio: savedStudio ?? daemon.state.config,
          } as never;
        case "provider_account_list":
          return {
            accounts: [
              {
                instance_id: "claude-1",
                account: "work",
                vendor: "claude",
                driver: "claude",
                billing: "subscription",
                enabled: true,
                models: ["sonnet", "haiku"],
              },
              {
                instance_id: "claude-2", account: "personal", vendor: "claude", driver: "claude",
                billing: "subscription", enabled: true, models: ["haiku"],
              },
              {
                instance_id: "codex-1",
                vendor: "codex",
                driver: "codex",
                billing: "subscription",
                enabled: true,
                models: ["gpt-6-luna"],
              },
            ],
          } as never;
        case "config_provenance":
          return { winning_layer: savedStudio ? "local" : "builtin" } as never;
        case "governance_dial_get":
          return { value: 75 } as never;
        case "routing_order_get": {
          const found = savedOrders.find((o) => o.role === op.role);
          return {
            revision,
            automatic: !found,
            chain: {
              entries: found?.entries ?? [
                { instance_id: "claude-1", model: "sonnet" },
                { instance_id: "codex-1", model: "gpt-6-luna" },
              ],
              policy: { preemptive_threshold_pct: 90 },
            },
          } as never;
        }
        case "routing_simulate":
          return { selected: { instance_id: "claude-1" } } as never;
        case "config_validate":
          return { valid: true, diagnostics: [] } as never;
        case "routing_order_set":
          sentRoutingSets.push(op);
          savedOrders = op.orders;
          revision += 1;
          return { revision } as never;
        case "config_set_local":
          savedStudio = op.value;
          generation += 1;
          return { generation } as never;
        default:
          return {} as never;
      }
    });

    render(SettingsView);
    const hub = await screen.findByTestId("settings-hub");
    await userEvent.click(within(hub).getByTestId("settings-page-providers-task-models"));
    await waitFor(() => expect(screen.getByTestId("settings-page-title")).toHaveTextContent("Models for each task"));

    const prioritySection = screen.getByRole("region", { name: "Per-task model priority" });
    await waitFor(() => expect(within(prioritySection).getByTestId("priority-research")).toBeInTheDocument());

    // Every workflow stage appears with its plain English label.
    for (const label of EXPECTED_STAGE_LABELS) {
      expect(within(prioritySection).getByText(label)).toBeVisible();
    }

    const review = within(prioritySection).getByRole("combobox", {name: "Add model to review"});
    expect(within(review).getByRole("option", {name: "Claude (work) · haiku"})).toHaveValue("claude/haiku#claude-1");
    expect(within(review).getByRole("option", {name: "Claude (personal) · haiku"})).toHaveValue("claude/haiku#claude-2");

    // Choose claude/haiku for Research and for Clarity check via the UI controls.
    for (const kind of ["research", "clarity"] as const) {
      const row = within(prioritySection).getByTestId(`priority-${kind}`);
      await userEvent.selectOptions(within(row).getByRole("combobox", { name: `Add model to ${kind}` }), "claude/haiku#claude-1");
      await userEvent.click(within(row).getByRole("button", { name: `Remove claude/sonnet#claude-1 from ${kind}` }));
      await userEvent.click(within(row).getByRole("button", { name: `Remove codex/gpt-6-luna#codex-1 from ${kind}` }));
    }

    const studio = screen.getByTestId("config-studio");
    const applyBtn = within(studio).getByRole("button", { name: /^Apply$/ });
    await waitFor(() => expect(applyBtn).toBeEnabled());
    await userEvent.click(applyBtn);

    await waitFor(() => expect(sentRoutingSets).toHaveLength(1));
    const orders = sentRoutingSets[0]!.orders;
    expect(orders.find((o) => o.role === "researcher")).toEqual({
      role: "researcher",
      entries: [{ instance_id: "claude-1", model: "haiku" }],
    });
    expect(orders.find((o) => o.role === "analyst")).toEqual({
      role: "analyst",
      entries: [{ instance_id: "claude-1", model: "haiku" }],
    });
  });
});
