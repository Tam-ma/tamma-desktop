import { afterEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";
import { tammaAi } from "./brain.svelte";

afterEach(() => {
  tammaAi.waits = [];
  tammaAi.lastRun = null;
  tammaAi.failure = null;
  tammaAi.status = null;
});

it("removes only the answered run's wait after the service accepts the answer", async () => {
  const pending = new Set(["run-a", "run-b"]);
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    const op = (args as { op: DaemonOp }).op;
    if (op.op === "brain_run_pending") {
      return { pending: Array.from(pending, (run_id) => ({ run_id, wait_id: "question", kind: "question" })) };
    }
    if (op.op === "brain_run_respond" && op.wait_id === "question" && op.choice === "answer" && op.answer === "continue") {
      pending.delete(op.run_id);
      return {};
    }
    throw new Error("answer declined");
  });
  const [first] = await tammaAi.loadWaits();
  expect(await tammaAi.respond(first!, "invalid")).toBe(false);
  expect(tammaAi.waits).toHaveLength(2);
  expect(await tammaAi.respond(first!, "answer", " continue ")).toBe(true);
  expect(tammaAi.waits.map((w) => w.runId)).toEqual(["run-b"]);
  expect((await tammaAi.loadWaits()).map((w) => w.runId)).toEqual(["run-b"]);
});

it("reloads the cancelled run by id after the service changes it", async () => {
  let status = "running";
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    const op = (args as { op: DaemonOp }).op;
    if (op.op === "brain_run_status" && op.run_id === "run-a") return { run_id: op.run_id, status };
    if (op.op === "brain_run_cancel" && op.run_id === "run-a") {
      status = "cancelled";
      return { cancelled: true };
    }
    return {};
  });
  expect(await tammaAi.cancelRun()).toBe(false);
  await tammaAi.refreshRun("run-a");
  expect(await tammaAi.cancelRun()).toBe(true);
  expect(tammaAi.lastRun).toMatchObject({ runId: "run-a", status: "cancelled" });
});
