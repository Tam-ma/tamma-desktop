import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { devruns, normalizeRun } from "./devruns.svelte";

const raw = { run_id: "run-docs", project_id: "docs", thread_id: "orc:docs", kind: "debug", status: "active", wait: { wait_id: "wait-1", kind: "question" } };
afterEach(() => { devruns.reset(); vi.restoreAllMocks(); });

it("refreshes a stale wait after the service refuses its answer", async () => {
  const before = normalizeRun(raw)!;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected command");
    if (args.op.op === "devruns_respond") throw new Error("Another answer was recorded");
    if (args.op.op === "devruns_list") return { runs: [{ ...raw, wait: null, status: "completed", updated_at_ms: Date.now() }] };
    return {};
  });
  expect(await devruns.respond(before, "more_info", { note: "new evidence" })).toBe(false);
  expect(devruns.error).toBe("Another answer was recorded");
  expect(devruns.runs).toMatchObject([{ runId: "run-docs", status: "completed", wait: null }]);
});

it("removes a cancelled run from ongoing work after reading its confirmed status", async () => {
  let active = true;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected command");
    if (args.op.op === "devruns_cancel" && args.op.run_id === raw.run_id) active = false;
    if (args.op.op === "devruns_list") return { runs: active ? [raw] : args.op.open_only ? [] : [{ ...raw, status: "cancelled", updated_at_ms: Date.now(), wait: null }] };
    return {};
  });
  await devruns.refresh();
  expect(devruns.ongoing().map(r => r.runId)).toEqual(["run-docs"]);
  expect(await devruns.cancel(raw.run_id)).toBe(true);
  expect(devruns.ongoing()).toEqual([]);
  expect(devruns.runs[0]?.status).toBe("cancelled");
});

it("reveals an existing handoff only once and leaves the other handoff visible after dismissal", () => {
  const child = normalizeRun({ ...raw, status: "completed" })!;
  const other = normalizeRun({ ...raw, run_id: "run-other", status: "completed" })!;
  devruns.runs = [child, other];
  devruns.reveal(other);
  devruns.reveal(child);
  devruns.reveal(child);
  expect(devruns.inProject("docs").map(r => r.runId)).toEqual(["run-docs", "run-other"]);
  expect(devruns.focusRun).toBe("run-docs");
  devruns.dismiss(child.runId);
  devruns.dismiss(child.runId);
  expect(devruns.inProject("docs").map(r => r.runId)).toEqual(["run-other"]);
  expect(devruns.revealed).toEqual(["run-other"]);
  expect(devruns.dismissed).toEqual(["run-docs"]);
});
