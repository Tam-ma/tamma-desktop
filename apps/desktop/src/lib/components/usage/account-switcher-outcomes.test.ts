import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { demoSnapshot } from "../../../test/fixtures/demo-data";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import AccountSwitcher from "./AccountSwitcher.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.accounts = demoSnapshot(0).accounts.slice(0, 1).map(a => ({ ...a, id: "backup", status: "standby", account: "Research" }));
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

async function chooseBackup() {
  await userEvent.click(screen.getByTestId("switcher-trigger"));
  await userEvent.click(await screen.findByTestId("switch-backup"));
}

it("asks for a workflow before opening a handoff", async () => {
  const request = vi.spyOn(daemon, "request");
  render(AccountSwitcher);
  await chooseBackup();
  expect(await screen.findByRole("alert")).toHaveTextContent("Select a workflow");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(request).not.toHaveBeenCalled();
});

it.each([new Error("Plan unavailable"), "Plan unavailable"])("surfaces a rejected handoff plan and keeps automatic routing", async failure => {
  daemon.state.activeProjectId = "workflow";
  vi.spyOn(daemon, "request").mockRejectedValue(failure);
  render(AccountSwitcher);
  await chooseBackup();
  expect(await screen.findByRole("alert")).toHaveTextContent("Plan unavailable");
  expect(screen.getByTestId("switcher-trigger")).toHaveAccessibleName(/Auto/);
  expect(screen.queryByRole("status")).toBeNull();
});

it("shows a pending plan, reads a fresh-thread handoff and restores automatic routing", async () => {
  daemon.state.activeProjectId = "workflow";
  let complete!: (value: object) => void;
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command !== "daemon_call" || !("op" in args) || args.op.op !== "handoff_plan" ||
      args.op.workflow_id !== "workflow" || args.op.target_instance_id !== "backup") throw new Error("Wrong handoff destination");
    return new Promise<object>(done => { complete = done; });
  });
  render(AccountSwitcher);
  await chooseBackup();
  expect(screen.getByRole("status")).toHaveTextContent("Planning context handoff");
  complete({ target_instance_id: "backup", handoff_id: "plan-42", summary: "Continue review" });
  const drawer = await screen.findByRole("dialog");
  expect(drawer).toHaveTextContent("Research");
  expect(drawer).toHaveTextContent("plan-42");
  expect(within(drawer).getByTestId("handoff-thread")).toHaveTextContent("fresh thread");
  expect(within(drawer).getByTestId("handoff-summary")).toHaveTextContent("Continue review");
  await userEvent.click(within(drawer).getByRole("button", { name: "Close" }));
  const trigger = screen.getByTestId("switcher-trigger");
  expect(trigger).toHaveAccessibleName(/Research/);
  await waitFor(() => expect(getComputedStyle(trigger).pointerEvents).not.toBe("none"));
  await userEvent.click(trigger);
  const menu = await screen.findByTestId("switcher-menu");
  await userEvent.click(within(menu).getByText("Auto — chain follows role"));
  expect(trigger).toHaveAccessibleName(/Auto/);
  expect(screen.queryByText("You selected this account.")).toBeNull();
});
