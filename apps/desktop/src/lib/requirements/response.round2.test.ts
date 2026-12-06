import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { normalizeRun, requirements } from "./requirements.svelte";

afterEach(() => {
  requirements.reset();
  vi.restoreAllMocks();
});
const row = { run_id: "run", project_id: "repo", wait: { wait_id: "wait", kind: "plan_decision" } };

it("declines to send responses for absent or invalid waits", async () => {
  const request = vi.spyOn(daemon, "request");
  for (const wait of [null, { wait_id: " " }]) {
    const run = normalizeRun({ ...row, wait })!;
    expect(run.wait).toBeNull();
    expect(await requirements.respond(run, "approve")).toBe(false);
  }
  expect(request).not.toHaveBeenCalled();
});

it("sends the person's note and requested plan change to the corresponding wait", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ runs: [] });
  expect(
    await requirements.respond(normalizeRun(row)!, "change", { note: " Keep scope ", change: " Add examples " }),
  ).toBe(true);
  expect(request).toHaveBeenCalledWith("daemon_call", {
    op: {
      op: "requirements_respond",
      run_id: "run",
      wait_id: "wait",
      choice: "change",
      note: "Keep scope",
      change: "Add examples",
      command_id: expect.any(String),
    },
  });
});

it("keeps the previous run when reads fail, retries resume, and exposes refused responses and routing", async () => {
  const request = vi.spyOn(daemon, "request").mockRejectedValue(new Error("Unavailable"));
  const run = normalizeRun(row)!;
  requirements.runs = [run];
  await requirements.resume("repo");
  await requirements.resume("repo");
  expect(
    request.mock.calls.filter(([, args]) => (args as { op: { op: string } }).op.op === "requirements_resume"),
  ).toHaveLength(2);
  expect(requirements.runs.map((r) => r.runId)).toEqual(["run"]);
  expect(await requirements.load("run")).toBeNull();
  expect(await requirements.respond(run, "approve")).toBe(false);
  // Shown in plain words, never tammad's own text.
  expect(requirements.error).toBe("requirements.error.failed");
  request.mockRejectedValueOnce(new Error("Message already routed"));
  expect(await requirements.route("run", "message", "answer")).toBe(false);
  expect(requirements.error).toBe("requirements.error.failed");
  request.mockResolvedValue({});
  expect(await requirements.cancel("run")).toBe(true);
  expect(requirements.runs).toEqual([]);
  expect(requirements.error).toBeNull();
});
