import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { usage, type TryAgainResult } from "../../stores/usage.svelte";
import TryAgainButton from "./TryAgainButton.svelte";

const outcomes = {
  back: [{ status: "back" }, "Available again"],
  still_out: [{ status: "still_out" }, "Still out of usage"],
  too_soon: [{ status: "too_soon" }, "Try again in a minute"],
  failed: [null, "Couldn't reach the account. Try again later."],
  resumed_work: [{ status: "next_task", resumed: true }, "Trying again with your waiting work."],
  next_task: [{ status: "next_task" }, "We'll use Work again for the next task."],
} satisfies Record<TryAgainResult, [unknown, string]>;

afterEach(() => {
  cleanup();
  usage.reset();
});

it.each(Object.entries(outcomes))("renders %s for the account that was retried", async (outcome, [reply, label]) => {
  let finish!: () => void;
  const gate = new Promise<void>((resolve) => { finish = resolve; });
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    const op = (args as { op: DaemonOp }).op;
    if (op.op === "quota_snapshot" || op.op === "budget_status") return {};
    if (op.op !== "limits_try_again" || op.instance_id !== "work") throw new Error("unexpected account");
    await gate;
    if (!reply) throw new Error("service unavailable");
    return reply;
  });
  render(TryAgainButton, { props: { id: "work", label: "Work" } });
  const button = screen.getByRole("button", { name: /Work/ });
  await fireEvent.click(button);
  expect(button).toBeDisabled();
  finish();
  await waitFor(() => expect(button).toBeEnabled());
  expect(screen.getByRole("status")).toHaveTextContent(label);
  expect(usage.tried["work"]).toBe(outcome);
});
