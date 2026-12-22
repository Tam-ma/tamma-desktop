import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "../stores/projection";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState, type Effect } from "../stores/reducer";
import { ENDED_SHOWN_MS, devruns, keyDocuments, normalizeDetail, normalizeRun, normalizeRuns } from "./devruns.svelte";

const NOW = 10_000_000;
const sha = (c: string) => c.repeat(64);

const hunt = {
  run_id: "dbg-1",
  kind: "debug",
  engine: "brain",
  project_id: "shop",
  thread_id: "orc:shop",
  status: "active",
  stage: "reproduce",
  round: 1,
  waiting_for: "human",
  waiting_for_you: true,
  title: "Fix crash on export",
  started_at_ms: NOW - 1000,
  updated_at_ms: NOW - 500,
  wait: {
    wait_id: "w-1",
    stage_id: "reproduce",
    kind: "question",
    reason_code: "not_reproduced",
    question: "",
    options: [{ id: "more_info" }, { id: "no_repro" }, { id: "escalate" }, { id: "bad id!" }],
    questions: [],
  },
  summary: { reproduced: false, masking: ["sleep_added", "../x"], checks: [{ stage: "gather", id: "logs", status: "done" }, { id: "x", status: "made-up" }] },
};

const coding = {
  run_id: "cod-1",
  kind: "coding",
  project_id: "shop",
  thread_id: "orc:shop",
  status: "escalated",
  stage: "green",
  outcome_code: "action_denied",
  started_at_ms: NOW - 5000,
  updated_at_ms: NOW - 1000,
  summary: { tests_written: 2, tests_failed: 2, red_tests_sha256: sha("a"), tests_passed: false, debug_runs: [{ run_id: "dbg-2", status: "active", stage: "hypothesize" }] },
};

function fake(runs: unknown[], sent: DaemonOp[] = []) {
  vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
    sent.push(args.op);
    if (args.op.op === "devruns_list") return { runs };
    if (args.op.op === "devruns_get") return runs.find((r) => (r as { run_id: string }).run_id === (args.op as { run_id: string }).run_id) ?? {};
    return {};
  }) as never);
  return sent;
}

afterEach(() => {
  devruns.reset();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("devruns payloads", () => {
  it("keep only closed values and ids from tammad", () => {
    const run = normalizeRun(hunt)!;
    expect(run.kind).toBe("debug");
    expect(run.engine).toBe("brain");
    expect(run.wait?.reasonCode).toBe("not_reproduced");
    expect(run.wait?.options).toEqual(["more_info", "no_repro", "escalate"]);
    expect(run.debug?.masking).toEqual(["sleep_added"]);
    expect(run.debug?.checks).toEqual([{ stage: "gather", id: "logs", status: "done" }]);
    expect(run.coding).toBeNull();
    // Not a run: a bad id, a bad kind, no project.
    expect(normalizeRun({ ...hunt, run_id: "a b" })).toBeNull();
    expect(normalizeRun({ ...hunt, kind: "deploy" })).toBeNull();
    expect(normalizeRun({ ...hunt, project_id: "" })).toBeNull();
    // An unknown stage shows as starting.
    expect(normalizeRun({ ...hunt, stage: "../etc" })?.stage).toBe("start");
    expect(normalizeRuns({ runs: [hunt, { nope: 1 }, coding] }).map((r) => r.runId)).toEqual(["dbg-1", "cod-1"]);
    const c = normalizeRun(coding)!;
    expect(c.coding).toMatchObject({ testsWritten: 2, testsFailed: 2, redTestsSha256: sha("a"), testsPassed: false });
    expect(c.coding?.debugRuns).toEqual([{ runId: "dbg-2", status: "active", stage: "hypothesize" }]);
    expect(c.outcomeCode).toBe("action_denied");
    // Why red was not accepted: a closed code, or nothing.
    expect(c.coding?.redRefused).toBeNull();
    const refused = (code: unknown) => normalizeRun({ ...coding, summary: { ...coding.summary, red_refused: code } })!.coding?.redRefused;
    expect(refused("old_test_broke")).toBe("old_test_broke");
    expect(refused("tests_already_pass")).toBe("tests_already_pass");
    expect(refused("no_evidence")).toBe("no_evidence");
    expect(refused("see /home/me/secret")).toBeNull();
  });

  it("reads hypotheses, experiments and the key documents", () => {
    const detail = normalizeDetail({
      ...hunt,
      hypotheses: [
        { id: "h1", rank: 1, round: 1, text: "Dates", status: "confirmed" },
        { id: "h1", rank: 1, round: 1, text: "duplicate", status: "untested" },
        { id: "evil", rank: 2, round: 1, text: "x", status: "confirmed" },
        { id: "h2", rank: 2, round: 1, text: "Rows", status: "sure" },
      ],
      experiments: [{ hypothesis_id: "h1", round: 1, prediction: "fails on 2019", result: "confirmed" }],
      documents: [
        { stage: "reproduce", step_seq: 2, kind: "test_report", sha256: sha("b"), body: "1 failed" },
        { stage: "root_cause", step_seq: 5, kind: "other", sha256: sha("c"), body: "old root cause" },
        { stage: "root_cause", step_seq: 8, kind: "other", sha256: sha("d"), body: "Root cause: dates" },
        { stage: "fix", step_seq: 9, kind: "patch", sha256: sha("e"), body: "diff" },
        { stage: "fix", step_seq: 9, kind: "patch", sha256: "not-a-hash", body: "dropped" },
      ],
      children: [coding, { run_id: "bad id" }],
    })!;
    expect(detail.hypotheses.map((h) => [h.id, h.status])).toEqual([
      ["h1", "confirmed"],
      ["h2", "untested"],
    ]);
    expect(detail.experiments).toHaveLength(1);
    expect(detail.documents).toHaveLength(4);
    expect(detail.children.map((c) => c.runId)).toEqual(["cod-1"]);
    const docs = keyDocuments(detail);
    expect(docs.evidence).toBeNull();
    expect(docs.rootCause?.body).toBe("Root cause: dates");
    expect(docs.fix?.body).toBe("diff");
    expect(docs.regression?.body).toBe("1 failed");
  });
});

describe("devruns store", () => {
  it("lists open runs and ones that ended a short while ago, in their project's thread", async () => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    const old = { ...coding, run_id: "cod-old", updated_at_ms: NOW - ENDED_SHOWN_MS - 1 };
    const other = { ...hunt, run_id: "dbg-other", thread_id: "orc:elsewhere" };
    fake([hunt, coding, old, other]);
    await devruns.refresh();
    expect(devruns.runs.map((r) => r.runId)).toEqual(["dbg-1", "cod-1", "dbg-other"]);
    expect(devruns.inProject("shop", NOW).map((r) => r.runId)).toEqual(["dbg-1", "cod-1"]);
    expect(devruns.ongoing().map((r) => r.runId)).toEqual(["dbg-1", "dbg-other"]);
    devruns.dismiss("cod-1");
    expect(devruns.inProject("shop", NOW).map((r) => r.runId)).toEqual(["dbg-1"]);
    expect(devruns.details["dbg-1"]?.title).toBe("Fix crash on export");
  });

  it("sends only the person's choices, with a command id, and trimmed answers", async () => {
    const sent = fake([hunt]);
    const run = normalizeRun(hunt)!;
    expect(await devruns.respond(run, "no_repro")).toBe(true);
    expect(await devruns.respond(run, "retry" as never)).toBe(false);
    expect(await devruns.respond(run, "answer", { answers: [{ questionId: "s1q1", answer: "  CSV  " }, { questionId: "s1q2", answer: " " }], note: "  " })).toBe(true);
    const responds = sent.filter((o) => o.op === "devruns_respond") as Extract<DaemonOp, { op: "devruns_respond" }>[];
    expect(responds.map((o) => o.choice)).toEqual(["no_repro", "answer"]);
    expect(responds[0]).toMatchObject({ run_id: "dbg-1", wait_id: "w-1" });
    expect(responds[0]?.command_id).toBeTruthy();
    expect(responds[1]?.answers).toEqual([{ question_id: "s1q1", answer: "CSV" }]);
    expect(responds[1]?.note).toBeUndefined();
  });

  it("resumes once per tammad instance and thread", async () => {
    const sent = fake([hunt]);
    await devruns.connected("store:1");
    await devruns.connected("store:1");
    await devruns.resume("shop");
    await devruns.resume("shop");
    await devruns.connected("store:2");
    expect(sent.filter((o) => o.op === "devruns_resume")).toEqual([
      { op: "devruns_resume" },
      { op: "devruns_resume", project_id: "shop" },
      { op: "devruns_resume" },
    ]);
  });

  it("includes runs on flow sub-threads (wf-... or own run_id) in the project thread", async () => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    const flowThread = { ...hunt, run_id: "dbg-flow", thread_id: "wf-01a29de0-9999", work_workflow_id: "wf-01a29de0-9999" };
    const ownThread = { ...coding, run_id: "cod-own", thread_id: "cod-own" };
    const other = { ...hunt, run_id: "dbg-other", thread_id: "orc:elsewhere" };
    fake([flowThread, ownThread, other]);
    await devruns.refresh();
    expect(devruns.inProject("shop", NOW).map((r) => r.runId)).toEqual(["dbg-flow", "cod-own"]);
  });

  it("never lets many ended runs push an open run out of the list", async () => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    const waiting = { ...hunt, run_id: "dbg-old", updated_at_ms: NOW - 10 * ENDED_SHOWN_MS };
    const ended = Array.from({ length: 50 }, (_, i) => ({ ...coding, run_id: `cod-${i}` }));
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      if (args.op.op !== "devruns_list") return {};
      return { runs: args.op.open_only ? [waiting] : ended };
    }) as never);
    await devruns.refresh();
    expect(devruns.ongoing().map((r) => r.runId)).toEqual(["dbg-old"]);
    expect(devruns.runs).toHaveLength(51);
  });

  it("reads the runs again on a reconnect to the same tammad", async () => {
    const sent = fake([hunt]);
    await devruns.connected("store:1");
    const lists = sent.filter((o) => o.op === "devruns_list").length;
    await devruns.connected("store:1");
    expect(sent.filter((o) => o.op === "devruns_list").length).toBeGreaterThan(lists);
  });

  it("opens a hand-off's debug run in the thread, even one dismissed or ended long ago", async () => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    fake([]);
    const old = normalizeRun({ ...hunt, run_id: "dbg-h", status: "completed", wait: null, updated_at_ms: NOW - 10 * ENDED_SHOWN_MS })!;
    devruns.dismiss("dbg-h");
    devruns.reveal(old);
    expect(devruns.inProject("shop", NOW).map((r) => r.runId)).toEqual(["dbg-h"]);
    expect(devruns.focusRun).toBe("dbg-h");
    await devruns.refresh();
    expect(devruns.inProject("shop", NOW).map((r) => r.runId)).toEqual(["dbg-h"]);
  });

  it("keeps a refusal in plain words", async () => {
    fake([hunt]);
    await devruns.refresh();
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("This question was already answered."));
    expect(await devruns.cancel("dbg-1")).toBe(false);
    expect(devruns.error).toContain("already answered");
  });
});

describe("devruns projection", () => {
  function ev(type: string, payload: Record<string, unknown>, seq: string): StoredEvent {
    return { seq, event_id: `e-${seq}`, type, schema_version: 1, recorded_at: "2026-12-03T10:00:00Z", correlation_id: `c-${seq}`, payload, tags: [] };
  }

  it("refreshes the runs on debug and coding events", () => {
    const s = initialDaemonState();
    applyStoredEvents(s, [], true, []);
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("DEVRUN.RUN.STARTED", { projectId: "shop", runId: "dbg-1", kind: "debug" }, "1"),
        ev("DEVRUN.RUN.WAITING", { projectId: "shop", runId: "dbg-1", waitId: "w-1", reasonCode: "not_reproduced", questions: 0 }, "2"),
        ev("DEVRUN.HANDOFF.STARTED", { projectId: "shop", runId: "cod-1" }, "3"),
        ev("DEVRUN.RUN.ESCALATED", { projectId: "shop", runId: "cod-1", code: "action_needs_approval" }, "4"),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "devruns.refresh")).toHaveLength(4);
  });
});
