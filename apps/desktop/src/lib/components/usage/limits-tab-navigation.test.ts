import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import LimitsTab from "./LimitsTab.svelte";
import FailoverChain from "./FailoverChain.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  vi.spyOn(daemon, "request").mockResolvedValue({});
  usage.snapshot = [];
});
afterEach(() => { cleanup(); usage.reset(); ui.closeView(); vi.restoreAllMocks(); });

it("opens provider setup from the empty account list", async () => {
  render(LimitsTab, { now: 1 });
  await fireEvent.click(screen.getByRole("button", { name: "Configure AI providers" }));
  expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "providers", "accounts"]);
});

function loadAccounts() {
  usage.snapshot = normalizeQuotaSnapshot({ accounts: ["First", "Second"].map(label => ({
    instance_id: label, projection: { account: label, provider: "codex" },
    reset_credits: [{ id: "credit-" + label, label: label + " credit" }],
    windows: [{ id: "week", kind: "weekly", used_percent: 90 }],
  })) });
}
it("opens the segment's own account and closes it when a later snapshot removes it", async () => {
  loadAccounts();
  render(LimitsTab, { now: 1 });
  await fireEvent.click(screen.getAllByTestId("segment")[0]!);
  const drawer = await screen.findByTestId("account-drawer");
  expect(within(drawer).getByText("First credit")).toBeVisible();
  usage.snapshot = [];
  await tick();
  expect(drawer).toHaveAttribute("data-state", "closed");
  expect(screen.queryByText("First credit")).toBeNull();
});

// BUG: a rejected reset for the last account is displayed when a different account drawer opens.
it.fails("clears the previous account's redemption error when opening another account", async () => {
  loadAccounts();
  vi.spyOn(usage, "redeem").mockRejectedValue(new Error("First credit expired"));
  render(LimitsTab, { now: 1 });
  await fireEvent.click(screen.getAllByTestId("account-row")[0]!);
  await fireEvent.click(screen.getByRole("button", { name: "Use reset" }));
  expect(within(screen.getByTestId("account-drawer")).getByRole("alert")).toHaveTextContent("First credit expired");
  await fireEvent.click(screen.getByRole("button", { name: "Close account details" }));
  await fireEvent.click(screen.getAllByTestId("account-row")[1]!);
  expect(screen.getByText("Second credit")).toBeVisible();
  expect(screen.queryByText("First credit expired")).toBeNull();
});

it.each([
  [{ fallback: { instance_id: "backup", instead_of: "primary" } }, "primary is out of usage — would continue on backup."],
  [{ status: "switched" }, "First choice unavailable"],
  [{ status: "suspended" }, "Paused: no account is available"],
  [{ status: "suspended", suspension: { reason: "budget reached" } }, "Paused: budget reached"],
] as const)("shows the daemon routing outcome and per-account exclusions, case %#", async (reply, message) => {
  vi.mocked(daemon.request).mockResolvedValue({ ...reply, decisions: [
    { instance_id: "primary", exclusions: [{ reason: "quota_exhausted", resets_at_ms: 10000 }] },
    { instance_id: "unready", next_eligible_at_ms: 5000, eligible: false },
  ] });
  render(FailoverChain, { now: 1 });
  expect(await screen.findByTestId("chain-status")).toHaveTextContent(message);
  expect(screen.getByTestId("chain-step-exhausted")).toHaveTextContent("out of usage until");
  expect(screen.getAllByTestId("chain-step")[1]).toHaveTextContent("excluded · back in");
});

it("shows a plain daemon rejection without a selected route", async () => {
  vi.mocked(daemon.request).mockRejectedValue("service offline");
  render(FailoverChain, { now: 1 });
  expect(await screen.findByRole("alert")).toHaveTextContent("service offline");
  expect(screen.queryByTestId("chain-status")).toBeNull();
});
