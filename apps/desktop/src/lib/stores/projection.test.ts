import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../i18n/catalog.ar";
import { en } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents, codingStatusLines, codingWaitText, formatAccountDisplayName, MACHINE_LIMITS, machineLimitText, MAX_DCB_LOG, providerHealthText, runApprovalCount, runChipText, seqGreater, subThreadWaitsOnApproval } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

// Every reset time below is shown relative to "now" (`Tue 23:39` inside six days, `Fri 18 Dec
// 19:00` beyond), so pin the clock: Mon 30 Nov 2026, 12:00 local time, whatever day CI runs on.
const NOW = new Date(2026, 10, 30, 12, 0);
beforeEach(() => {
  vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
});
afterEach(() => {
  vi.useRealTimers();
});

let n = 0;
function ev(type: string, payload: Record<string, unknown>, seq?: string): StoredEvent {
  n += 1;
  return {
    seq: seq ?? String(n),
    event_id: `e-${n}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-28T10:00:00Z",
    correlation_id: `c-${n}`,
    payload,
    tags: [],
  };
}

function live() {
  const s = initialDaemonState();
  const fx: Effect[] = [];
  applyStoredEvents(s, [], true, fx);
  n = 0;
  return s;
}

describe("seqGreater", () => {
  it("compares decimal strings beyond 2^53 without precision loss", () => {
    expect(seqGreater("10", "9")).toBe(true);
    expect(seqGreater("9", "10")).toBe(false);
    expect(seqGreater("9007199254740993", "9007199254740992")).toBe(true);
    expect(seqGreater("0007", "7")).toBe(false);
    expect(seqGreater("7", "7")).toBe(false);
  });
});

describe("live projection", () => {
  it("keeps the latest chat.ask per project through progress, duplicate delivery and replay until the person replies", () => {
    const s = live();
    const note = (text: string) => ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", text });
    const ask = (projectId: string, text: string) => ev("ORC.MESSAGE.APPENDED", { projectId, author: "orc", text, asks: true });
    const events = [
      note("Ready?"),
      ev("ORC.MESSAGE.APPENDED", { projectId: "shop", text: "Invalid flag", asks: "true" }),
    ];
    applyStoredEvents(s, events, false, []);
    const shop = () => s.projects.find((p) => p.id === "shop")!;
    expect(shop().status).toBe("idle");
    const first = ask("shop", "Which column?");
    const other = ask("docs", "Which format?");
    const latest = ask("shop", "Should blanks stay last?");
    const pending = [first, other, latest, note("Checking the file."), ev("PROVIDER_RUN.FINISH.SUCCEEDED", {})];
    applyStoredEvents(s, pending, false, []);
    applyStoredEvents(s, pending, false, []);
    expect(shop()).toMatchObject({ status: "waiting_decision", pendingQuestion: { id: latest.event_id, text: "Should blanks stay last?" } });
    expect(s.decisions).toHaveLength(0);
    const reply = ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", author: "user", text: "Yes." });
    applyStoredEvents(s, [reply], false, []);
    expect(shop().pendingQuestion).toBeUndefined();
    expect(shop().status).toBe("idle");
    expect(s.projects.find((p) => p.id === "docs")?.pendingQuestion?.text).toBe("Which format?");
    const projects = structuredClone(s.projects);
    applyStoredEvents(s, [...events, ...pending, reply], true, []);
    expect(s.projects).toEqual(projects);
    expect(s.threads["shop"]?.filter((row) => row.id === latest.event_id)).toHaveLength(1);
  });

  it("uses the payload projectId and boolean asks flag even when the event omits the text", () => {
    const s = live();
    const tagged = ev("ORC.MESSAGE.APPENDED", { text: "Proceed?", asks: true });
    tagged.tags = [{ key: "projectId", value: "shop" }];
    applyStoredEvents(s, [tagged, ev("ORC.MESSAGE.APPENDED", { projectId: 42, asks: true })], false, []);
    expect(s.projects).toHaveLength(0);
    const question = ev("ORC.MESSAGE.APPENDED", { projectId: "shop", asks: true });
    applyStoredEvents(s, [question], false, []);
    expect(s.projects[0]?.pendingQuestion).toMatchObject({ id: question.event_id, text: "" });
    applyStoredEvents(s, [ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop" })], false, []);
    expect(s.projects[0]?.pendingQuestion).toBeUndefined();
  });

  it("raises attention only for live questions still open at the end of the batch", () => {
    const s = live();
    const fx: Effect[] = [];
    const ask = () => ev("ORC.MESSAGE.APPENDED", { projectId: "shop", text: "Which column?", asks: true });
    const reply = () => ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", text: "Name." });
    applyStoredEvents(s, [ask()], false, fx, true);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Which column?");
    applyStoredEvents(s, [reply(), ask(), reply()], false, fx);
    expect(fx.filter((e) => e.type === "attention")).toEqual([]);
    applyStoredEvents(s, [ask()], false, fx);
    expect(fx.filter((e) => e.type === "attention")).toEqual([{ type: "attention", tab: "lawh" }]);
  });

  it("keeps a chat question pending through workflow and requirements updates until the person replies", () => {
    const s = live();
    const projectId = "shop";
    const run = { project_id: projectId, workflow_id: "work" };
    applyStoredEvents(s, [
      ev("ORC.TRIGGER.RECEIVED", { projectId, messageId: "wake", workflowId: "work", kind: "run.asks" }),
      ev("ORC.MESSAGE.APPENDED", { projectId, inReplyTo: "wake", text: "Proceed?", asks: true }),
      ev("REQUIREMENTS.RUN.WAITING", { projectId, workId: "work", askedBy: "orchestrator" }),
      ev("REQUIREMENTS.RUN.ANSWERED", { projectId, workId: "work", answeredBy: "orchestrator" }),
      ev("WORKFLOW.RUN.RESUMED", run),
      ev("WORKFLOW.RUN.COMPLETED", run),
    ], true, []);
    expect(s.projects[0]).toMatchObject({ status: "waiting_decision", pendingQuestion: { text: "Proceed?" } });
    applyStoredEvents(s, [ev("ORC.MESSAGE.SUBMITTED", { projectId, text: "Yes." })], false, []);
    expect(s.projects[0]?.status).toBe("idle");
  });

  it("projects the failed stage reason and clears it when the stage resumes", () => {
    const s = live();
    const stage = {subThreadId: "wf:implement", workflowId: "wf", projectId: "p", title: "Implement"};
    const failure = {code: "IMPLEMENT.TEST_COMMAND.MISSING", message: "Set a test command for this project.", details: {}};
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", {...stage, status: "error", failure})], false, []);
    expect(s.subThreads[0]?.failure).toEqual(failure);
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", {...stage, status: "running"})], false, []);
    expect(s.subThreads[0]?.failure).toBeUndefined();
  });

  it("starts from an empty projection (no demo rows) on reset", () => {
    const s = live();
    expect(s.projects).toEqual([]);
    expect(s.decisions).toEqual([]);
    expect(s.quota.level).toBe("unknown");
  });

  it("dedupes replayed events by seq and bounds the raw DCB log", () => {
    const s = live();
    const fx: Effect[] = [];
    const reg = ev("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "One" }, "5");
    applyStoredEvents(s, [reg], false, fx);
    applyStoredEvents(s, [reg, ev("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "Stale" }, "4")], false, fx);
    expect(s.projects.map((p) => p.name)).toEqual(["One"]);
    expect(s.lastSeq).toBe("5");
    const many = Array.from({ length: MAX_DCB_LOG + 20 }, (_, i) => ev("UNKNOWN.THING.HAPPENED", {}, String(100 + i)));
    applyStoredEvents(s, many, false, fx);
    expect(s.dcb.length).toBe(MAX_DCB_LOG);
  });

  it("marks a project completed from either spelling of its id", () => {
    const s = live();
    applyStoredEvents(s, [ev("PROJECT.COMPLETION.FLAGGED", { project_id: "p1", completed: true }, "1")], false, []);
    expect(s.projects.find((p) => p.id === "p1")?.completed).toBe(true);
    applyStoredEvents(s, [ev("PROJECT.COMPLETION.FLAGGED", { projectId: "p1", completed: false }, "2")], false, []);
    expect(s.projects.find((p) => p.id === "p1")?.completed).toBe(false);
  });

  it("ignores malformed payloads instead of guessing", () => {
    const s = live();
    applyStoredEvents(s, [ev("POLICY.AUTONOMY.CHANGED", { value: 12 }), ev("POLICY.AUTONOMY.CHANGED", { value: "90" }), ev("PROJECT.COMPLETION.FLAGGED", { projectId: 3 })], false, []);
    expect(s.autonomy).toBe(initialDaemonState().autonomy);
    expect(s.projects).toEqual([]);
  });

  it("projects Lawh publish and real READING_ROOM answer/settled events without optimistic increments", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "d1",
          projectId: "p1",
          title: "Pick",
          severity: "always_escalate",
          options: [{ id: "a", label: "A", votes: 0 }, { id: "b", label: "B" }, { label: "no id" }],
        }),
        ev("READING_ROOM.ANSWER.RECORDED", {
          decisionId: "d1",
          revision: 1,
          seq: 1,
          answerId: "an-1",
          optionId: "a",
          votes: { a: 1 },
          threshold: 2,
        }),
        ev("READING_ROOM.ANSWER.RECORDED", {
          decisionId: "d1",
          revision: 1,
          seq: 2,
          answerId: "an-2",
          optionId: "b",
          votes: { a: 1, b: 1 },
          threshold: 2,
        }),
        // Journal-only LAWH.DECISION.VOTED is ignored.
        ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "b", voter: "you" }),
      ],
      false,
      fx,
    );
    const d = s.decisions[0]!;
    expect(d.severity).toBe("always_escalate");
    expect(d.options.map((o) => [o.id, o.votes])).toEqual([["a", 1], ["b", 1]]);
    expect(d.revision).toBe(1);
    expect(d.answerSeq).toBe(2);
    expect(d.quorum).toBe(2);
    expect(fx).toContainEqual({ type: "attention", tab: "lawh" });
    expect(s.threads["p1"]?.some((i) => i.kind === "decision")).toBe(true);

    applyStoredEvents(
      s,
      [
        ev("READING_ROOM.DECISION.SETTLED", {
          decisionId: "d1",
          pageId: "pg-1",
          revision: 1,
          optionId: "b",
          agreeing: 2,
          pageStatus: "decided",
        }),
      ],
      false,
      [],
    );
    expect(d.lockedOption).toBe("b");
    expect(d.status).toBe("decided");
    expect(d.lawhStatus).toBe("answered");

    const revFx: Effect[] = [];
    applyStoredEvents(
      s,
      [ev("READING_ROOM.DECISION.REVISED", { decisionId: "d1", pageId: "pg-1", revision: 2, status: "stale", transition: "reworded" })],
      false,
      revFx,
    );
    expect(d.revision).toBe(2);
    expect(d.lawhStatus).toBe("stale");
    expect(d.status).toBe("pending");
    expect(revFx).toContainEqual({ type: "lawh.refresh" });
  });

  it("keeps a run waiting for a flow store flow, by the run it waits to start and whether the store can be read", () => {
    const s = live();
    const fx: Effect[] = [];
    const wait = (p: Record<string, unknown>) =>
      applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "flow_off", ...p })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    wait({ run: "debug", reason: "flow_turned_off", bookmark_id: "adl.debug" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "debug" });
    wait({ run: "coding", reason: "flow_store_unreadable" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding", store: "unreadable" });
    wait({ run: "coding", reason: "flow_store_address_unusable" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding", store: "address" });
    wait({ run: "coding", reason: "flow_store_client_unusable" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding", store: "client" });
    // A switch the store wrote that is not a boolean: it can't be read, never "switched off".
    wait({ run: "coding", reason: "flow_switch_unreadable", bookmark_id: "adl.coding" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding", store: "switch" });
    wait({ run: "debug", reason: "flow_switch_unreadable", bookmark_id: "adl.debug" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "debug", store: "switch" });
    // A reason this app does not know is not read as "switched off" either.
    wait({ run: "coding", reason: "flow_something_new" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding", store: "other" });
    // An event from before the run was named: coding, the run work waits on most.
    wait({ reason: "flow_turned_off", bookmark_id: "adl.coding" });
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toEqual({ run: "coding" });
    applyStoredEvents(s, [ev("WORKFLOW.RUN.RESUMED", { workflow_id: "wf-1", project_id: "shop", status: "running", stage_id: "implement", resumed_by: "flow_on" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toBeUndefined();
    // Another wait is not a flow wait.
    wait({ run: "coding", reason: "flow_turned_off" });
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "limits", accounts: [] })], false, fx);
    expect(s.workflowRuns["wf-1"]!.waitingForFlow).toBeUndefined();
  });

  it("shows a run waiting for an account with its local resume time, then clears it on resume", () => {
    const s = live();
    const fx: Effect[] = [];
    const resumes = new Date(2026, 11, 1, 23, 39).getTime();
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "plan", gate: "limits", reason: "limits", accounts: ["GLM Work"], resumesAtMs: resumes })], false, fx);
    const run = s.workflowRuns["wf-1"]!;
    expect(run.status).toBe("waiting");
    expect(run.waitingForLimits).toEqual({ accounts: ["GLM Work"], accountIds: [], resumesAt: resumes, canAutoCheck: true });
    expect(s.projects.find((p) => p.id === "shop")?.currentTask).toMatch(/^Waiting for GLM Work — resumes at \w{3} 23:39$/);

    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "plan", gate: "limits", accounts: ["GLM Work"], resumesAtMs: null })], false, fx);
    expect(s.projects.find((p) => p.id === "shop")?.currentTask).toBe("Waiting for GLM Work — reset time unknown; resumes when it's back");

    // Nothing can tell when it is back: say so plainly, and point at Try again.
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "plan", gate: "limits", accounts: ["GLM Work"], accountIds: ["glm"], resumesAtMs: null, canAutoCheck: false })], false, fx);
    expect(s.workflowRuns["wf-1"]!.waitingForLimits?.accountIds).toEqual(["glm"]);
    expect(s.projects.find((p) => p.id === "shop")?.currentTask).toBe("GLM Work can't tell us when it's back. Press Try again, or check the account.");

    applyStoredEvents(s, [ev("WORKFLOW.RUN.RESUMED", { workflow_id: "wf-1", project_id: "shop", status: "running", stage_id: "plan", resumed_by: "limits" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.waitingForLimits).toBeUndefined();
    expect(s.workflowRuns["wf-1"]!.status).toBe("running");
  });

  it("shows a step the load gate holds as this computer being busy, in words, until it leaves the gate", () => {
    for (const end of ["released", "waited_out", "failed", "cancelled", "closed"]) {
      const s = live();
      const fx: Effect[] = [];
      applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running", stage_id: "implement" })], false, fx);
      const gate = (outcome: string, over: string[]) =>
        applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { flowId: "machine.load.check", projectId: "shop", workflowId: "wf-1", step: "build", outcome, over, unknown: [], unreadable: [], waitedMs: 0 })], false, fx);
      gate("queued", []);
      expect(s.workflowRuns["wf-1"]!.waitingForMachine).toBeUndefined();
      gate("held", ["memory", "heavy_steps.build"]);
      const run = s.workflowRuns["wf-1"]!;
      expect(run.waitingForMachine?.limits).toEqual(["memory", "heavy_steps.build"]);
      // The limit in words, never the gate's name for it.
      expect(runChipText(run, 0)).toBe("Waiting: this computer is busy (memory, builds)");
      expect(s.projects.find((p) => p.id === "shop")?.currentTask).toBe("Waiting: this computer is busy (memory, builds)");
      gate(end, ["memory"]);
      expect(s.workflowRuns["wf-1"]!.waitingForMachine, end).toBeUndefined();
      expect(runChipText(s.workflowRuns["wf-1"]!, 0), end).not.toMatch(/busy/);
      expect(s.projects.find((p) => p.id === "shop")?.currentTask, end).not.toMatch(/busy/);
    }
  });

  it("clears the project's line at the end of a hold only when the line still says that hold", () => {
    const s = live();
    const fx: Effect[] = [];
    const line = () => s.projects.find((p) => p.id === "shop")?.currentTask;
    const gate = (outcome: string, over: string[] = []) =>
      applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { workflowId: "wf-1", projectId: "shop", step: "build", outcome, over })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    // An end with no hold before it leaves the line alone.
    applyStoredEvents(s, [ev("PROJECT.REGISTRATION.RECORDED", { projectId: "shop", currentTask: "Sorting the rows" })], false, fx);
    gate("queued");
    gate("released");
    expect(line()).toBe("Sorting the rows");
    // A line something else wrote during the hold survives its end.
    gate("held", ["memory"]);
    expect(line()).toBe("Waiting: this computer is busy (memory)");
    applyStoredEvents(s, [ev("PROJECT.REGISTRATION.RECORDED", { projectId: "shop", currentTask: "Sorting the rows" })], false, fx);
    gate("released");
    expect(line()).toBe("Sorting the rows");
  });

  it("clears the hold's line in whatever language it was shown in", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { workflowId: "wf-1", projectId: "shop", outcome: "held", over: ["disk"] })], false, fx);
    expect(s.projects.find((p) => p.id === "shop")?.currentTask).toMatch(/busy/);
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { workflowId: "wf-1", projectId: "shop", outcome: "released", over: [] })], false, fx);
      expect(s.projects.find((p) => p.id === "shop")?.currentTask).toBe("");
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  it("forgets the hold when the run ends", () => {
    for (const end of ["WORKFLOW.RUN.COMPLETED", "WORKFLOW.RUN.FAILED", "WORKFLOW.RUN.CANCELLED"]) {
      const s = live();
      const fx: Effect[] = [];
      applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
      applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { workflowId: "wf-1", projectId: "shop", outcome: "held", over: ["cpu"] })], false, fx);
      applyStoredEvents(s, [ev(end, { workflow_id: "wf-1", project_id: "shop" })], false, fx);
      expect(s.workflowRuns["wf-1"]!.waitingForMachine, end).toBeUndefined();
      expect(s.projects.find((p) => p.id === "shop")?.currentTask, end).not.toMatch(/busy/);
    }
  });

  it("says the held step in Arabic too", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("MACHINE.LOAD.HELD", { workflowId: "wf-1", projectId: "shop", outcome: "held", over: ["disk", "cpu"] })], false, fx);
    // Arabic is behind its experimental flag.
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      expect(runChipText(s.workflowRuns["wf-1"]!, 0)).toBe("بانتظار: هذا الحاسوب مشغول (مساحة القرص، المعالج)");
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
  });

  it("has every load gate limit in words in both catalogs, and a word for one it does not know", () => {
    for (const limit of MACHINE_LIMITS) {
      const key = `machine.limit.${limit}`;
      expect(key in en, key).toBe(true);
      expect(key in ar, key).toBe(true);
      expect(machineLimitText(limit)).not.toContain("_");
    }
    expect(machineLimitText("heavy_steps.something_new")).toBe("other work");
  });

  it("shows a run waiting on its own coding run as coding, not as waiting on you", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", bookmark_id: "cod-1", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "red" } })], false, fx);
    const run = s.workflowRuns["wf-1"]!;
    expect(run.status).toBe("waiting");
    expect(run.codingWait).toEqual({ kind: "coding", step: "red" });
    expect(codingWaitText(run.codingWait!)).toBe("coding · writing failing tests");
    // Busy, not waiting on you.
    expect(s.projects.find((p) => p.id === "shop")?.status).toBe("running");

    // A wait on the person (a task gate) is still waiting on you.
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "acceptance" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.codingWait).toBeUndefined();
    expect(s.projects.find((p) => p.id === "shop")?.status).toBe("waiting_decision");

    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "private text" } })], false, fx);
    expect(codingWaitText(s.workflowRuns["wf-1"]!.codingWait!)).toBe("coding");
    applyStoredEvents(s, [ev("WORKFLOW.RUN.RESUMED", { workflow_id: "wf-1", project_id: "shop", status: "running", stage_id: "implement" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.codingWait).toBeUndefined();
  });

  it("shows the stage sub-thread waiting on you only while something is asked of the person", () => {
    const s = live();
    const fx: Effect[] = [];
    const work = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...payload })], false, fx);
    const dev = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "cod-1", kind: "coding", projectId: "shop", workId: "wf-1", parentRunId: null, status: "active", ...payload })], false, fx);
    const stage = { subThreadId: "wf-1:implement", workflowId: "wf-1", projectId: "shop", agent: "implementer", title: "Implement" };
    const sub = () => s.subThreads.find((t) => t.id === "wf-1:implement")!;
    work("WORKFLOW.RUN.STARTED", { status: "running" });
    applyStoredEvents(s, [ev("SUBTHREAD.SPAWN.RECORDED", { ...stage, status: "running" })], false, fx);
    // As an older daemon says it: the run waits on its own coding run, then the sub-thread "waits".
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "start" } });
    expect(sub().status).toBe("running");
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "waiting" })], false, fx);
    expect(sub().status).toBe("running");
    dev("DEVRUN.RUN.STEPPED", { stage: "red" });
    expect(sub().status).toBe("running");

    // The coding run asks you something: now it waits on you, until you answer.
    dev("DEVRUN.RUN.WAITING", { stage: "green", reasonCode: "no_root_cause" });
    expect(sub().status).toBe("waiting");
    dev("DEVRUN.RUN.ANSWERED", { stage: "green" });
    expect(sub().status).toBe("running");
    // Its own debug hand-off is not a question for you.
    dev("DEVRUN.RUN.WAITING", { stage: "green", reasonCode: "needs_debug" });
    expect(sub().status).toBe("running");

    // A task gate (a decision for you) still waits on you, and resuming clears it.
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "test_command" });
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "waiting" })], false, fx);
    expect(sub().status).toBe("waiting");
    work("WORKFLOW.RUN.RESUMED", { status: "running", stage_id: "implement" });
    expect(sub().status).toBe("running");
  });

  it("shows the stage sub-thread waiting on you while its busy coding run waits on a tool approval", () => {
    const s = live();
    const fx: Effect[] = [];
    const stage = { subThreadId: "wf-1:implement", workflowId: "wf-1", projectId: "shop", agent: "implementer", title: "Implement" };
    const sub = () => s.subThreads.find((t) => t.id === "wf-1:implement")!;
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("SUBTHREAD.SPAWN.RECORDED", { ...stage, status: "running" })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "green" } })], false, fx);
    expect(sub().status).toBe("running");

    // The daemon says the stage waits on you (a tool approval): taken as given, though the
    // run still looks busy on its own coding run.
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "waiting", waitingOn: "person" })], false, fx);
    expect(sub().status).toBe("waiting");
    expect(s.projects.find((p) => p.id === "shop")!.status).toBe("waiting_decision");
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "running", waitingOn: "coding" })], false, fx);
    expect(sub().status).toBe("running");

    // The live approvals: a coding turn's runs under `wf-1:coding`, which no sub-thread has.
    const runs = s.workflowRuns;
    const coding = [{ projectId: "shop", subThreadId: "wf-1:coding" }];
    expect(subThreadWaitsOnApproval(sub(), runs, [])).toBe(false);
    expect(subThreadWaitsOnApproval(sub(), runs, coding)).toBe(true);
    expect(subThreadWaitsOnApproval(sub(), runs, [{ projectId: "shop", subThreadId: "wf-1:debug" }])).toBe(true);
    // Another run's approval, or another project's, is not this stage's.
    expect(subThreadWaitsOnApproval(sub(), runs, [{ projectId: "shop", subThreadId: "wf-10:coding" }])).toBe(false);
    expect(subThreadWaitsOnApproval(sub(), runs, [{ projectId: "home", subThreadId: "wf-1:coding" }])).toBe(false);
    // Only the run's current stage waits on it; a stage that is done does not.
    expect(subThreadWaitsOnApproval({ ...sub(), id: "wf-1:plan" }, runs, coding)).toBe(false);
    expect(subThreadWaitsOnApproval({ ...sub(), status: "done" }, runs, coding)).toBe(false);
  });

  it("forgets a cancelled debug hand-off's question: its coding run works on", () => {
    const s = live();
    const fx: Effect[] = [];
    const work = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...payload })], false, fx);
    const debug = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "dbg-1", kind: "debug", projectId: "shop", workId: "wf-1", parentRunId: "cod-1", status: "active", ...payload })], false, fx);
    const stage = { subThreadId: "wf-1:implement", workflowId: "wf-1", projectId: "shop", agent: "implementer", title: "Implement" };
    const sub = () => s.subThreads.find((t) => t.id === "wf-1:implement")!;
    work("WORKFLOW.RUN.STARTED", { status: "running" });
    applyStoredEvents(s, [ev("SUBTHREAD.SPAWN.RECORDED", { ...stage, status: "running" })], false, fx);
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "green" } });
    debug("DEVRUN.RUN.WAITING", { stage: "intake", reasonCode: "clarify" });
    expect(sub().status).toBe("waiting");
    expect(s.workflowRuns["wf-1"]!.codingAsks).toBeDefined();

    debug("DEVRUN.RUN.CANCELLED", { stage: "intake", status: "cancelled" });
    expect(s.workflowRuns["wf-1"]!.codingAsks).toBeUndefined();
    expect(sub().status).toBe("running");
    expect(s.projects.find((p) => p.id === "shop")!.status).toBe("running");
  });

  it("a coding question held for the Orchestrator does not ask you until it gives it to you", () => {
    const s = live();
    const fx: Effect[] = [];
    const coding = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "cod-1", kind: "coding", projectId: "shop", workId: "wf-1", status: "active", ...payload })], false, fx);
    const work = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...payload })], false, fx);
    work("WORKFLOW.RUN.STARTED", { status: "running" });
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "red" } });
    coding("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", heldFor: "orchestrator" });
    expect(s.workflowRuns["wf-1"]!.codingAsks).toBeUndefined();
    expect(s.workflowRuns["wf-1"]!.codingWait).toEqual({ kind: "coding", step: "red" });
    // The Orchestrator gave it to the person: now it asks you.
    coding("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", askedBy: "orchestrator" });
    expect(s.workflowRuns["wf-1"]!.codingAsks).toEqual({ kind: "coding", step: "red" });
  });

  it("a question held for the Orchestrator keeps its project running until the person gets it", () => {
    const s = live();
    const fx: Effect[] = [];
    const work = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...payload })], false, fx);
    const coding = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "cod-1", kind: "coding", projectId: "shop", workId: "wf-1", status: "active", ...payload })], false, fx);
    const stage = { subThreadId: "wf-1:implement", workflowId: "wf-1", projectId: "shop", agent: "implementer", title: "Implement" };
    const sub = () => s.subThreads.find((t) => t.id === "wf-1:implement")!;
    const project = () => s.projects.find((p) => p.id === "shop")!;
    work("WORKFLOW.RUN.STARTED", { status: "running" });
    applyStoredEvents(s, [ev("SUBTHREAD.SPAWN.RECORDED", { ...stage, status: "running" })], false, fx);
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "red" } });

    // The coding run's question is held: the stage still works (tammad says so too).
    coding("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", heldFor: "orchestrator" });
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "running", waitingOn: "coding" })], false, fx);
    expect(sub().status).toBe("running");
    expect(project().status).toBe("running");

    // The Orchestrator gives it to the person: now it needs you.
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "waiting", waitingOn: "person" })], false, fx);
    coding("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", askedBy: "orchestrator" });
    expect(sub().status).toBe("waiting");
    expect(project().status).toBe("waiting_decision");

    // A stopped run's card held for the Orchestrator: the run works on.
    coding("DEVRUN.RUN.ESCALATED", { stage: "red", status: "escalated" });
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "escalation", waiting_on: "orchestrator", held_for: "orchestrator" });
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "running", waitingOn: "orchestrator" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.heldForOrchestrator).toBe(true);
    expect(sub().status).toBe("running");
    expect(project().status).toBe("running");

    // It reaches the person: their card waits on them.
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "escalation", waiting_on: "person", asked_by: "orchestrator" });
    applyStoredEvents(s, [ev("SUBTHREAD.STATUS.CHANGED", { ...stage, status: "waiting", waitingOn: "person" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.heldForOrchestrator).toBeUndefined();
    expect(sub().status).toBe("waiting");
    expect(project().status).toBe("waiting_decision");
  });

  it("refreshes requirements when a held message is resolved", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [ev("REQUIREMENTS.ROUTE.RESOLVED", { projectId: "shop", runId: "req-1", messageId: "m-1", route: "dismiss" })], false, fx);
    expect(fx).toContainEqual({ type: "requirements.refresh", projectId: "shop" });
  });

  it("says from workflow.status whether a coding run is busy, stalled or waits for you", () => {
    expect(codingStatusLines({ status: "waiting" } as never)).toEqual([]);
    const coding = { kind: "coding", step: "red", running: true, waiting_for_person: false, pending_approvals: 0, stalled: false };
    expect(codingStatusLines({ waiting_on: "coding", coding })).toEqual(["Coding — writing failing tests"]);
    expect(codingStatusLines({ waiting_on: "person", coding: { ...coding, running: false, pending_approvals: 1 } })).toEqual(["Waiting for you: 1 tool approval"]);
    expect(codingStatusLines({ waiting_on: "person", coding: { ...coding, running: false, pending_approvals: 2 } })).toEqual(["Waiting for you: 2 tool approvals"]);
    expect(codingStatusLines({ waiting_on: "person", coding: { ...coding, running: false, waiting_for_person: true } })).toEqual(["Coding is waiting for your answer"]);
    expect(codingStatusLines({ waiting_on: "stalled", coding: { ...coding, running: false, stalled: true, stalled_reason: "call_failed" } })).toEqual([
      "A step couldn’t start. Resume work to try again.",
    ]);
    // A debug hand-off says debugging.
    const debug = { ...coding, kind: "debug", step: "reproduce" };
    expect(codingStatusLines({ waiting_on: "coding", coding: debug })).toEqual(["Debugging — reproducing the bug"]);
    expect(codingStatusLines({ waiting_on: "person", coding: { ...debug, running: false, waiting_for_person: true } })).toEqual([
      "Debugging is waiting for your answer",
    ]);
  });

  it("follows the work run's coding run: its step, its questions and its end", () => {
    const s = live();
    const fx: Effect[] = [];
    const work = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...payload })], false, fx);
    const dev = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "cod-1", kind: "coding", projectId: "shop", workId: "wf-1", parentRunId: null, status: "active", ...payload })], false, fx);
    const run = () => s.workflowRuns["wf-1"]!;
    const project = () => s.projects.find((p) => p.id === "shop")!;
    work("WORKFLOW.RUN.STARTED", { status: "running" });
    work("WORKFLOW.RUN.WAITING", { status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "start" } });
    expect(codingWaitText(run().codingWait!)).toBe("coding · starting");

    dev("DEVRUN.RUN.STEPPED", { stage: "red" });
    expect(run().codingWait).toEqual({ kind: "coding", step: "red" });
    expect(project().status).toBe("running");

    // Asks you something: waiting on you until you answer.
    dev("DEVRUN.RUN.WAITING", { stage: "green", reasonCode: "no_root_cause" });
    expect(run().codingWait).toBeUndefined();
    expect(run().codingAsks).toEqual({ kind: "coding", step: "green" });
    expect(runChipText(run(), 0)).toBe("Waiting");
    expect(project().status).toBe("waiting_decision");
    dev("DEVRUN.RUN.ANSWERED", { stage: "green" });
    expect(run().codingWait).toEqual({ kind: "coding", step: "green" });
    expect(project().status).toBe("running");

    // Its debug hand-off works on: still coding, and the child's end hands back.
    dev("DEVRUN.RUN.WAITING", { stage: "green", reasonCode: "needs_debug" });
    expect(run().codingWait).toEqual({ kind: "coding", step: "green" });
    // As the daemon says it: the hand-off starts, then the coding run notes it started it.
    applyStoredEvents(s, [ev("DEVRUN.RUN.STARTED", { runId: "dbg-1", kind: "debug", projectId: "shop", workId: "wf-1", parentRunId: "cod-1", stage: "reproduce" })], false, fx);
    dev("DEVRUN.HANDOFF.STARTED", { stage: "green" });
    expect(codingWaitText(run().codingWait!)).toBe("debugging · reproducing the bug");
    applyStoredEvents(s, [ev("DEVRUN.RUN.STEPPED", { runId: "dbg-1", kind: "debug", projectId: "shop", workId: "wf-1", parentRunId: "cod-1", stage: "reproduce" })], false, fx);
    expect(codingWaitText(run().codingWait!)).toBe("debugging · reproducing the bug");
    applyStoredEvents(s, [ev("DEVRUN.RUN.COMPLETED", { runId: "dbg-1", kind: "debug", projectId: "shop", workId: "wf-1", parentRunId: "cod-1", stage: "review" })], false, fx);
    expect(run().codingWait).toBeDefined();

    // Debugging ended without a root cause and the question came to you.
    dev("DEVRUN.RUN.WAITING", { stage: "green", reasonCode: "needs_debug", waitingFor: "human" });
    expect(run().codingAsks).toEqual({ kind: "coding", step: "green" });
    expect(run().codingWait).toBeUndefined();
    dev("DEVRUN.RUN.ANSWERED", { stage: "green" });
    expect(run().codingWait).toEqual({ kind: "coding", step: "green" });

    // The coding run ends: nothing of it is left.
    dev("DEVRUN.RUN.COMPLETED", { stage: "self_review", status: "completed" });
    expect(run().codingWait).toBeUndefined();
    expect(run().codingAsks).toBeUndefined();
  });

  it("a coding run stopped on a failed call shows stalled until it steps on", () => {
    const s = live();
    const fx: Effect[] = [];
    const dev = (type: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev(type, { runId: "cod-1", kind: "coding", projectId: "shop", workId: "wf-1", parentRunId: null, status: "active", ...payload })], false, fx);
    const run = () => s.workflowRuns["wf-1"]!;
    const project = () => s.projects.find((p) => p.id === "shop")!;
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "red" } })], false, fx);
    expect(project().status).toBe("running");

    dev("DEVRUN.RUN.STALLED", { stage: "red", reasonCode: "call_failed" });
    expect(run().codingWait).toBeUndefined();
    expect(run().codingStalled).toEqual({ kind: "coding", step: "red" });
    expect(runChipText(run(), 0)).toBe("Coding paused · resume to try again");
    expect(project().status).toBe("waiting_decision");

    // The next call that goes through steps it on: coding again.
    dev("DEVRUN.RUN.STEPPED", { stage: "red" });
    expect(run().codingStalled).toBeUndefined();
    expect(run().codingWait).toEqual({ kind: "coding", step: "red" });
    expect(project().status).toBe("running");

    // An answer clears it too.
    dev("DEVRUN.RUN.STALLED", { stage: "green", reasonCode: "call_failed" });
    dev("DEVRUN.RUN.ANSWERED", { stage: "green" });
    expect(run().codingStalled).toBeUndefined();
    expect(run().codingWait).toEqual({ kind: "coding", step: "green" });

    // The person runs a held step again: coding again at once, not at the retried turn's end.
    dev("DEVRUN.RUN.STALLED", { stage: "green", reasonCode: "call_failed" });
    fx.length = 0;
    dev("DEVRUN.RUN.RETRIED", { stage: "green", retriedBy: "person" });
    expect(run().codingStalled).toBeUndefined();
    expect(run().codingWait).toEqual({ kind: "coding", step: "green" });
    expect(project().status).toBe("running");
    expect(fx).toContainEqual({ type: "devruns.refresh", projectId: "shop" });

    // A mid-run update refusal shows waiting-for-update copy and keeps the Update Tamma button on the thread note.
    dev("DEVRUN.RUN.STALLED", { stage: "green", reasonCode: "update_required", errorCode: "PROTOCOL.UPDATE_REQUIRED" });
    expect(run().codingStalled).toEqual({ kind: "coding", step: "green", updateRequired: true });
    expect(runChipText(run(), 0)).toBe("Waiting for update");
    expect(
      codingStatusLines({
        waiting_on: "stalled",
        coding: { kind: "coding", step: "green", running: false, stalled: true, stalled_reason: "update_required" },
      }),
    ).toEqual([en["tammaAi.guide.updateRequiredWaiting"]]);

    // When another error replaces the update wait, the live chip changes to match the card.
    dev("DEVRUN.RUN.STALLED", { stage: "green", reasonCode: "call_failed" });
    expect(run().codingStalled).toEqual({ kind: "coding", step: "green" });
    expect(runChipText(run(), 0)).toBe("Coding paused · resume to try again");

    // Returning to update_required switches the chip back.
    dev("DEVRUN.RUN.STALLED", { stage: "green", reasonCode: "update_required", errorCode: "PROTOCOL.UPDATE_REQUIRED" });
    expect(runChipText(run(), 0)).toBe("Waiting for update");

    fx.length = 0;
    applyStoredEvents(s, [ev("REQUIREMENTS.RUN.STALLED", { projectId: "shop", runId: "req-1", reasonCode: "update_required" })], false, fx);
    expect(fx).toContainEqual({ type: "requirements.refresh", projectId: "shop" });

    applyStoredEvents(
      s,
      [ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", kind: "run.update_required_waiting", runId: "cod-1", text: "ignored" })],
      false,
      fx,
    );
    const note = s.threads["shop"]!.at(-1);
    expect(note).toMatchObject({
      kind: "message",
      role: "orc",
      updateRequired: true,
      updateWaitingRunId: "cod-1",
      text: en["tammaAi.guide.updateRequiredWaiting"],
    });

    // After a cancel, the note "This run is kept" no longer looks current and drops the Update button.
    dev("DEVRUN.RUN.CANCELLED", { stage: "green", code: "cancelled" });
    const settled = s.threads["shop"]!.at(-1);
    expect(settled).toMatchObject({
      kind: "message",
      role: "orc",
      text: en["tammaAi.guide.updateRequiredCancelled"],
    });
    expect(settled?.kind === "message" ? settled.updateRequired : undefined).toBeUndefined();

    // The same cancel settling applies to requirements runs.
    applyStoredEvents(
      s,
      [ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", kind: "run.update_required_waiting", runId: "req-1", text: "ignored" })],
      false,
      fx,
    );
    applyStoredEvents(
      s,
      [ev("REQUIREMENTS.RUN.CANCELLED", { projectId: "shop", runId: "req-1", code: "cancelled" })],
      false,
      fx,
    );
    const reqSettled = s.threads["shop"]!.at(-1);
    expect(reqSettled).toMatchObject({
      kind: "message",
      role: "orc",
      text: en["tammaAi.guide.updateRequiredCancelled"],
    });
    expect(reqSettled?.kind === "message" ? reqSettled.updateRequired : undefined).toBeUndefined();
  });

  it("clears the update-waiting note when a refused run moves into a wait or retry", () => {
    const s = live();
    const fx: Effect[] = [];
    const appendWaitingNote = (runId: string) =>
      applyStoredEvents(
        s,
        [ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", kind: "run.update_required_waiting", runId, text: "ignored" })],
        false,
        fx,
      );

    // Requirements run refused mid-run, then after the update the server asks a question.
    appendWaitingNote("req-q");
    const reqNoteBefore = s.threads["shop"]!.at(-1);
    expect(reqNoteBefore).toMatchObject({ kind: "message", updateRequired: true, updateWaitingRunId: "req-q" });
    applyStoredEvents(
      s,
      [ev("REQUIREMENTS.RUN.WAITING", { projectId: "shop", runId: "req-q", waitId: "w-1", kind: "question", questions: 2 })],
      false,
      fx,
    );
    const reqNoteAfter = s.threads["shop"]!.at(-1);
    expect(reqNoteAfter?.kind === "message" ? reqNoteAfter.updateRequired : undefined).toBeUndefined();
    expect(reqNoteAfter?.kind === "message" ? reqNoteAfter.updateWaitingRunId : undefined).toBeUndefined();

    // Devrun refused mid-run, then after the update the server asks a question.
    appendWaitingNote("cod-q");
    applyStoredEvents(
      s,
      [ev("DEVRUN.RUN.WAITING", { projectId: "shop", runId: "cod-q", kind: "coding", stage: "green", reasonCode: "clarify", questions: 1 })],
      false,
      fx,
    );
    const devWaitAfter = s.threads["shop"]!.at(-1);
    expect(devWaitAfter?.kind === "message" ? devWaitAfter.updateRequired : undefined).toBeUndefined();
    expect(devWaitAfter?.kind === "message" ? devWaitAfter.updateWaitingRunId : undefined).toBeUndefined();

    // Devrun refused mid-run, then retried.
    appendWaitingNote("cod-r");
    applyStoredEvents(
      s,
      [ev("DEVRUN.RUN.RETRIED", { projectId: "shop", runId: "cod-r", kind: "coding", stage: "green", retriedBy: "person" })],
      false,
      fx,
    );
    const devRetryAfter = s.threads["shop"]!.at(-1);
    expect(devRetryAfter?.kind === "message" ? devRetryAfter.updateRequired : undefined).toBeUndefined();
    expect(devRetryAfter?.kind === "message" ? devRetryAfter.updateWaitingRunId : undefined).toBeUndefined();
  });

  it("a run that starts out waiting on its coding run's question or its stall still follows it", () => {
    const s = live();
    const fx: Effect[] = [];
    const work = (id: string, payload: Record<string, unknown>) =>
      applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: id, project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", ...payload })], false, fx);
    work("wf-1", { waiting_on: "person", coding: { kind: "debug", step: "reproduce" } });
    expect(s.workflowRuns["wf-1"]!.codingAsks).toEqual({ kind: "debug", step: "reproduce" });
    expect(s.workflowRuns["wf-1"]!.codingWait).toBeUndefined();
    applyStoredEvents(s, [ev("DEVRUN.RUN.ANSWERED", { runId: "dbg-1", kind: "debug", projectId: "shop", workId: "wf-1", parentRunId: null, stage: "reproduce" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.codingAsks).toBeUndefined();
    expect(s.workflowRuns["wf-1"]!.codingWait).toEqual({ kind: "debug", step: "reproduce" });

    work("wf-2", { waiting_on: "stalled", coding: { kind: "coding", step: "green" } });
    expect(s.workflowRuns["wf-2"]!.codingStalled).toEqual({ kind: "coding", step: "green" });
    expect(runChipText(s.workflowRuns["wf-2"]!, 0)).toBe("Coding paused · resume to try again");
    applyStoredEvents(s, [ev("DEVRUN.RUN.STEPPED", { runId: "cod-2", kind: "coding", projectId: "shop", workId: "wf-2", parentRunId: null, stage: "green" })], false, fx);
    expect(s.workflowRuns["wf-2"]!.codingStalled).toBeUndefined();
    expect(s.workflowRuns["wf-2"]!.codingWait).toEqual({ kind: "coding", step: "green" });

    // Any other gate waiting on you is not a coding run's.
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-3", project_id: "shop", status: "waiting", stage_id: "plan", gate: "task", waiting_on: "person" })], false, fx);
    expect(s.workflowRuns["wf-3"]!.codingAsks).toBeUndefined();
  });

  it("a run that ends forgets its coding run", () => {
    for (const [type, extra] of [
      ["WORKFLOW.RUN.COMPLETED", {}],
      ["WORKFLOW.RUN.CANCELLED", {}],
      ["WORKFLOW.RUN.REJECTED", {}],
      ["WORKFLOW.RUN.FAILED", { message: "x" }],
    ] as const) {
      const s = live();
      const fx: Effect[] = [];
      applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "person", coding: { kind: "coding", step: "red" } })], false, fx);
      s.workflowRuns["wf-1"]!.codingWait = { kind: "coding", step: "red" };
      s.workflowRuns["wf-1"]!.codingStalled = { kind: "coding", step: "red" };
      applyStoredEvents(s, [ev(type, { workflow_id: "wf-1", project_id: "shop", ...extra })], false, fx);
      const run = s.workflowRuns["wf-1"]!;
      expect([type, run.codingWait, run.codingAsks, run.codingStalled]).toEqual([type, undefined, undefined, undefined]);
    }
  });

  it("a completed stage ends a coding wait, and a pending tool approval waits on you", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-1", project_id: "shop", status: "running" })], false, fx);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.WAITING", { workflow_id: "wf-1", project_id: "shop", status: "waiting", stage_id: "implement", gate: "devrun", waiting_on: "coding", coding: { kind: "coding", step: "red" } })], false, fx);
    const run = s.workflowRuns["wf-1"]!;
    const approvals = [
      { projectId: "shop", subThreadId: "wf-1:coding" },
      { projectId: "shop", subThreadId: "wf-10:coding" },
      { projectId: "other", subThreadId: "wf-1:coding" },
    ];
    expect(runApprovalCount(run, approvals)).toBe(1);
    expect(runChipText(run, 1)).toBe("waiting for you · 1 tool approval");
    expect(runChipText(run, 3)).toBe("waiting for you · 3 tool approvals");
    expect(runChipText(run, 0)).toBe("coding · writing failing tests");

    applyStoredEvents(s, [ev("WORKFLOW.STAGE.COMPLETED", { workflow_id: "wf-1", project_id: "shop", status: "running", stage_id: "implement" })], false, fx);
    expect(s.workflowRuns["wf-1"]!.status).toBe("running");
    expect(s.workflowRuns["wf-1"]!.codingWait).toBeUndefined();
  });

  it("re-reads the limits when an account is changed or removed and when the Orchestrator reports a provider problem", () => {
    const reads = (type: string, payload: Record<string, unknown>) => {
      const fx: Effect[] = [];
      applyStoredEvents(live(), [ev(type, payload)], false, fx);
      return fx.filter((e) => e.type === "limits.read").length;
    };
    expect(reads("PROVIDER.ACCOUNT.UPDATED", { accountId: "glm", enabled: false })).toBe(1);
    expect(reads("PROVIDER.ACCOUNT.REMOVED", { accountId: "glm" })).toBe(1);
    expect(reads("PROVIDER.ACCOUNT.TOOLS_HIDDEN", { accountId: "opencode", hidden: true, reason: "never_listed" })).toBe(1);
    expect(reads("PROVIDER.ACCOUNT.TOOLS_HIDDEN", { accountId: "opencode", hidden: false, reason: null })).toBe(1);
    expect(reads("ORC.MESSAGE.APPENDED", { projectId: "p", text: "x", author: "orc", messageId: "m1", kind: "provider.health", providerHealth: { event: "sign_in", account: { accountId: "codex", provider: "codex", account: "Work" } } })).toBe(1);
    expect(reads("ORC.MESSAGE.APPENDED", { projectId: "p", text: "hi", author: "orc", messageId: "m2" })).toBe(0);
  });

  it("keeps an account's run-out state but never raises a banner: the Orchestrator tells the person in the chat", () => {
    const s = live();
    const fx: Effect[] = [];
    const resets = new Date(2026, 11, 1, 23, 39).getTime();
    applyStoredEvents(s, [ev("PROVIDER.LIMIT.NOTICE", { accountId: "glm", provider: "GLM", account: "Work", notice: "out", window: "5h", resetsAt: resets })], false, fx);
    expect(s.accounts.find((a) => a.id === "glm")?.status).toBe("exhausted");
    // The bars and badges re-read the fresh limits, once per batch of events.
    expect(fx.filter((e) => e.type === "limits.read")).toHaveLength(1);
    applyStoredEvents(s, [ev("PROVIDER.LIMIT.NOTICE", { accountId: "zai", provider: "Z.ai", account: "Team", notice: "out", resetsAt: resets, resetSource: "estimated", limits: { state: "out", resets_at_ms: resets, source: "estimated" } })], false, fx);
    expect(s.accounts.find((a) => a.id === "zai")?.limit).toMatchObject({ state: "out", source: "estimated" });
    applyStoredEvents(s, [ev("PROVIDER.LIMIT.NOTICE", { accountId: "glm", notice: "back", detection: "early" })], false, fx);
    expect(s.accounts.find((a) => a.id === "glm")?.status).toBe("standby");
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "codex-work", provider: "codex", account: "codex-work", status: "active" }),
        ev("PROVIDER.QUOTA.RECOVERED", { accountId: "claude-hamza", switchedFrom: "codex-work", provider: "claude", account: "claude-Hamza" }),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
  });

  it("deduplicates doubled provider prefixes in account names", () => {
    expect(formatAccountDisplayName("claude", "claude-Hamza")).toBe("claude-Hamza");
    expect(formatAccountDisplayName("claude", "Claude")).toBe("Claude");
    expect(formatAccountDisplayName("claude", "claude_work")).toBe("claude_work");
    expect(formatAccountDisplayName("claude", "Claude Code")).toBe("Claude Code");
    expect(formatAccountDisplayName("claude", "claude:pro")).toBe("claude:pro");
    expect(formatAccountDisplayName("claude", "claude/team")).toBe("claude/team");
    expect(formatAccountDisplayName("claude", "claude(personal)")).toBe("claude(personal)");
    expect(formatAccountDisplayName("GLM", "Work")).toBe("GLM Work");
    expect(formatAccountDisplayName("Z.ai", "Team")).toBe("Z.ai Team");
    expect(formatAccountDisplayName("Pi", "")).toBe("Pi");
    expect(formatAccountDisplayName("pi", "pipeline")).toBe("pi pipeline");
  });

  it("shows the Orchestrator's provider notices as normal chat messages in the person's language", () => {
    const s = live();
    const fx: Effect[] = [];
    const resets = new Date(2026, 11, 18, 19, 0).getTime();
    const kimi = { accountId: "kimi", provider: "kimi", account: "kimi-code" };
    const claude = { accountId: "claude-msd", provider: "claude", account: "claude-msd" };
    const notice = (id: string, providerHealth: Record<string, unknown>, text = "fallback text") =>
      ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", kind: "provider.health", messageId: id, text, providerHealth });
    applyStoredEvents(
      s,
      [
        notice("m-out", { event: "out", account: kimi, resetsAt: resets, fallback: claude }),
        notice("m-sign", { event: "sign_in", account: { accountId: "codex", provider: "codex", account: "codex" }, fallback: claude }),
        notice("m-down", { event: "unreachable", account: { accountId: "gemini", provider: "Gemini", account: "Ultra" }, fallback: null }),
        notice("m-back", { event: "back", account: kimi, switchedBack: true }),
        notice("m-move", { event: "switched", account: kimi, to: claude, reason: "preemptive" }),
        notice("m-new", { event: "from-a-newer-daemon", account: kimi }, "Plain text from the daemon."),
      ],
      false,
      fx,
    );
    const texts = (s.threads["shop"] ?? []).flatMap((i) => (i.kind === "message" && i.role === "orc" ? [i.text] : []));
    expect(texts[0]).toBe("kimi-code is out until Fri 18 Dec 19:00; I'll use claude-msd meanwhile.");
    expect(texts.slice(1)).toEqual([
      "codex needs sign-in; I'll use claude-msd meanwhile.",
      "Gemini Ultra isn't responding, and no other ranked account is ready, so work waits until it's back. You can sign in to another account in Settings → AI accounts.",
      "kimi-code is back; switching back to it.",
      "kimi-code is nearly used up, so I moved work to claude-msd.",
      "Plain text from the daemon.",
    ]);
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
    expect(providerHealthText({ event: "out", account: kimi, resetsAt: null, fallback: claude })).toBe("kimi-code is out of usage; I'll use claude-msd until it's back.");
    expect(providerHealthText({ event: "sign_in", account: kimi, fallback: null })).toMatch(/work waits until you sign in again/);
    expect(providerHealthText(null)).toBeNull();
    // A provider's own plugin or config hides Tamma's tools: what to check, no fallback.
    const hidden = providerHealthText({ event: "tools_hidden", account: kimi, fallback: null });
    expect(hidden).toMatch(/^kimi-code's own plugins or settings are hiding Tamma's tools from the model/);
    expect(hidden).toMatch(/Tamma doesn't change that tool's own config/);
    expect(providerHealthText({ event: "tools_back", account: kimi })).toBe("Tamma's tools reach kimi-code again.");
    expect(providerHealthText({ event: "hooks_off", account: claude })).toMatch(/^Your Claude Code or project settings have hooks\. They don't run in Tamma, on claude-msd/);
    expect(providerHealthText({ event: "files_left_out", account: claude, files: ["CLAUDE.md", ".env"], more: 0 })).toMatch(/for Claude: CLAUDE\.md, \.env\. They lead out/);
    expect(providerHealthText({ event: "files_left_out", account: claude, files: ["*"], more: 0 })).toMatch(/couldn't check where all of them lead/);
    expect(providerHealthText({ event: "files_left_out", account: claude, files: ["CLAUDE.md"], more: 3 })).toMatch(/CLAUDE\.md and 3 more\. They/);
    expect(providerHealthText({ event: "cannot_run", code: "claude_code_outdated", account: claude, fallback: kimi })).toBe("claude-msd needs a newer Claude Code; I'll use kimi-code meanwhile.");
    expect(providerHealthText({ event: "cannot_run", code: "claude_code_no_answer", account: claude, fallback: kimi })).toMatch(/rebuild the SDK bridge if the account uses it; I'll use kimi-code meanwhile\.$/);
    expect(providerHealthText({ event: "cannot_run", code: "claude_code_did_not_ask", account: claude, fallback: kimi })).toMatch(/^claude-msd used a tool without asking Tamma/);
    expect(providerHealthText({ event: "cannot_run", code: "claude_code_managed", account: claude, fallback: kimi })).toMatch(/keeps Claude Code from asking Tamma first; I'll use kimi-code meanwhile\.$/);
  });

  it.each([
    "flows.missing",
    "flows.unusable",
    "prompts.downloading",
    "prompts.offline",
    "prompts.failing",
    "prompts.update_needed",
    "prompts.cannot_save",
    "flows.held_unavailable",
    "flows.held_off",
    "flows.held_turned_off",
    "flows.held_too_deep",
    "flows.held_invalid",
    "flows.held_recent",
    "flows.held_expired",
    "flows.held_not_allowed",
    "flows.held_asker_unknown",
    "flows.held_failed",
  ] as const)("says %s in the person's language", (kind) => {
    const said = (messageId: string) => ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", kind, messageId, text: "From the daemon." });
    const s = live();
    try {
      i18n.setLocale("en");
      applyStoredEvents(s, [said("m1")], false, []);
      i18n.setExperimental(["arabic"]);
      i18n.setLocale("ar");
      applyStoredEvents(s, [said("m2")], false, []);
    } finally {
      i18n.setLocale("en");
      i18n.setExperimental([]);
    }
    const texts = (s.threads["shop"] ?? []).flatMap((row) => (row.kind === "message" ? [row.text] : []));
    expect(texts.slice(-2)).toEqual([en[kind], ar[kind]]);
  });

  it("fails over on QUOTA.EXHAUSTED and switches back on QUOTA.RECOVERED", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "claude", provider: "Claude", account: "Max", status: "active", live: { pct: 40 } }),
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "codex", provider: "OpenAI", account: "Pro", status: "standby", live: { pct: 10 } }),
      ],
      false,
      fx,
    );
    expect(s.quota).toMatchObject({ provider: "Claude", account: "Max", sessionPct: 40 });

    applyStoredEvents(s, [ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", to: "codex", task: "D5-2" })], false, fx);
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("exhausted");
    expect(s.quota.provider).toBe("OpenAI");
    expect(s.failover.at(-1)).toMatchObject({ from: "claude", to: "codex", reason: "exhausted" });

    applyStoredEvents(s, [ev("PROVIDER.QUOTA.RECOVERED", { accountId: "claude", switchedFrom: "codex", live: { pct: 3 } })], false, fx);
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("active");
    expect(s.accounts.find((a) => a.id === "codex")?.status).toBe("standby");
    expect(s.failover.at(-1)).toMatchObject({ from: "codex", to: "claude", reason: "recovered" });
    expect(s.quota.provider).toBe("Claude");
    // The switch back is the Orchestrator's chat message now, never a banner.
    expect(fx.some((e) => e.type === "notice")).toBe(false);
  });

  it("records a quota failover once from FELL_BACK, TRIGGERED and EXHAUSTED, marks its handoff, and shows no banner", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "claude", provider: "Claude", account: "Max", status: "active", live: { pct: 99 } }),
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "codex", provider: "OpenAI", account: "Pro", status: "standby", live: { pct: 10 } }),
      ],
      false,
      fx,
    );
    // What the hub records for one `SwitchReason::Exhausted` switch, in its order.
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.FAILOVER.TRIGGERED", { workflowId: "w1", task: "D5-2", from: "claude", to: "codex", cause: "exhausted" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", role: "implementer", mode: "automatic", fromAccountId: "claude", fromModel: "opus", fromReason: "out_of_usage", toAccountId: "codex", toModel: "gpt", toPosition: 1, window: "session", resetsAt: null }),
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", status: "exhausted", to: "codex", task: "D5-2", workflowId: "w1" }),
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", handoffId: "h1", targetInstanceId: "codex", fromInstanceId: "claude", strategy: "summary", coveredRuns: [1], throughOrdinal: 1, summaryBytes: 120, generator: "deterministic" }),
      ],
      false,
      fx,
    );
    expect(s.failover).toHaveLength(1);
    expect(s.failover[0]).toMatchObject({ from: "claude", to: "codex", reason: "exhausted", task: "D5-2", workflowId: "w1", carried: true });
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("exhausted");
    expect(s.accounts.find((a) => a.id === "codex")?.status).toBe("active");
    expect(s.quota.provider).toBe("OpenAI");
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);

    // The same switch delivered again under later sequence numbers (same event ids) adds
    // nothing: the projection itself, not the sequence check, keeps it one entry.
    const again = live();
    const replay = [
      ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w2", mode: "automatic", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
      ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", to: "codex", workflowId: "w2" }),
    ];
    applyStoredEvents(again, replay, false, fx);
    expect(again.failover).toHaveLength(1);
    applyStoredEvents(again, replay.map((e, i) => ({ ...e, seq: String(100 + i) })), false, fx);
    expect(again.lastSeq).toBe("101");
    expect(again.failover).toHaveLength(1);
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
  });

  it("records a routing fallback, a nearly-used-up move and an accepted offer from FELL_BACK alone", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "claude", provider: "Claude", account: "Max", status: "active", live: { pct: 92 } }),
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "codex", provider: "OpenAI", account: "Pro", status: "standby", live: { pct: 10 } }),
        // Nearly used up: the account still runs, so it is not marked out.
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", mode: "automatic", fromAccountId: "claude", fromReason: "nearly_used_up", toAccountId: "codex" }),
      ],
      false,
      fx,
    );
    expect(s.failover.at(-1)).toMatchObject({ from: "claude", to: "codex", reason: "preemptive", workflowId: "w1" });
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("standby");
    expect(s.accounts.find((a) => a.id === "codex")?.status).toBe("active");

    // The person accepted the offered switch: a manual switch, one entry with its EXHAUSTED.
    applyStoredEvents(
      s,
      [
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w2", mode: "accepted", fromAccountId: "codex", fromReason: "out_of_usage", toAccountId: "claude" }),
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "codex", to: "claude", workflowId: "w2" }),
      ],
      false,
      fx,
    );
    expect(s.failover).toHaveLength(2);
    expect(s.failover.at(-1)).toMatchObject({ from: "codex", to: "claude", reason: "manual", workflowId: "w2" });
    expect(s.accounts.find((a) => a.id === "codex")?.status).toBe("exhausted");

    // Incomplete or self-referencing records are ignored; a handoff with no switch marks nothing.
    applyStoredEvents(
      s,
      [
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w3", fromAccountId: "claude" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w3", fromAccountId: "claude", toAccountId: "claude" }),
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w9", targetInstanceId: "gemini" }),
      ],
      false,
      fx,
    );
    expect(s.failover).toHaveLength(2);
    expect(s.failover.some((f) => f.carried)).toBe(false);
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
  });

  it("keeps the specific reason when EXHAUSTED arrives before FELL_BACK", () => {
    const s = live();
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", to: "codex", workflowId: "w1" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", mode: "accepted", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "codex", to: "gemini", workflowId: "w2" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w2", mode: "automatic", fromAccountId: "codex", fromReason: "nearly_used_up", toAccountId: "gemini" }),
        // Exhausted naming itself as where the work went is no switch.
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "gemini", to: "gemini", workflowId: "w3" }),
      ],
      false,
      [],
    );
    expect(s.failover.map((f) => [f.workflowId, f.from, f.to, f.reason])).toEqual([
      ["w1", "claude", "codex", "manual"],
      ["w2", "codex", "gemini", "preemptive"],
    ]);
  });

  it("marks a switch carried only by its own work's handoff from the account it left", () => {
    const s = live();
    applyStoredEvents(
      s,
      [
        // An unnamed switch is not joined by a named one, nor the reverse.
        ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", to: "codex" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w2", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
        // w1: A -> B with nothing carried (a fresh step or a review).
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", fromAccountId: "a", fromReason: "out_of_usage", toAccountId: "b" }),
        // A routine later turn on B is handed B's own history: not the switch's handoff.
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", targetInstanceId: "b", fromInstanceId: "b" }),
        // An older event without a source says nothing about the switch either.
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", targetInstanceId: "b" }),
        // A handoff naming no work never marks the switch naming none either.
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { targetInstanceId: "codex", fromInstanceId: "claude" }),
        // Another work's handoff from A to B does not mark w1's switch.
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w9", targetInstanceId: "b", fromInstanceId: "a" }),
      ],
      false,
      [],
    );
    expect(s.failover.map((f) => [f.workflowId ?? null, f.from, f.to])).toEqual([
      [null, "claude", "codex"],
      ["w2", "claude", "codex"],
      ["w1", "a", "b"],
    ]);
    expect(s.failover.some((f) => f.carried)).toBe(false);

    // w1 moves on, B -> C; a late handoff to B does not reach back to the superseded A -> B.
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.FAILOVER.SWITCHED", { workflowId: "w1", from: "b", to: "c", kind: "error" }),
        ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", targetInstanceId: "b", fromInstanceId: "a" }),
      ],
      false,
      [],
    );
    expect(s.failover.some((f) => f.carried)).toBe(false);

    // The handoff of B's work to C marks only the latest switch.
    applyStoredEvents(s, [ev("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", targetInstanceId: "c", fromInstanceId: "b" })], false, []);
    expect(s.failover.filter((f) => f.carried).map((f) => [f.from, f.to])).toEqual([["b", "c"]]);
  });

  it("keeps two different works' quota switches apart and a later switch of the same work", () => {
    const s = live();
    applyStoredEvents(
      s,
      [
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w2", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
        ev("PROVIDER.FAILOVER.SWITCHED", { workflowId: "w1", from: "codex", to: "claude", kind: "error" }),
        ev("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", fromAccountId: "claude", fromReason: "out_of_usage", toAccountId: "codex" }),
      ],
      false,
      [],
    );
    expect(s.failover.map((f) => [f.workflowId, f.from, f.to])).toEqual([
      ["w1", "claude", "codex"],
      ["w2", "claude", "codex"],
      ["w1", "codex", "claude"],
      ["w1", "claude", "codex"],
    ]);
  });
});

it("replays a late steer mirror with its correlated acknowledgement and reply", () => {
  const s = live();
  const stage = { subThreadId: "w:plan", projectId: "p", agent: "planner", workflowId: "w" };
  applyStoredEvents(s, [
    ev("SUBTHREAD.SPAWN.RECORDED", stage),
    ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "steer_delivered", message_id: "one" } }),
    ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "turn_finished", consumed_steers: ["one"], result: { output: "Updated the plan" } } }),
    ev("SUBTHREAD.STEER.SUBMITTED", { ...stage, steerEventId: "one", text: "Include tests" }),
    ev("SUBTHREAD.STEER.SUBMITTED", { ...stage, steerEventId: "two", text: "Include timing" }),
  ], false, []);
  expect(s.threads["p"]).toMatchObject([{ agentReply: "Updated the plan" }, { agentReply: "" }]);
  expect(s.steerReceipts["one"]).toBeDefined();
  expect(s.steerReceipts["two"]).toBeUndefined();
});

it("reads an older thread that stored session, tool, usage and rate-limit chunks like a newer one", () => {
  // Turns no longer store these streamed chunks (each has its own record); threads from before
  // still hold them, and they change nothing that is shown.
  const stage = { subThreadId: "w:plan", projectId: "p", agent: "planner", workflowId: "w" };
  const turn = (older: boolean) => [
    ev("SUBTHREAD.SPAWN.RECORDED", stage),
    ...(older
      ? [
          ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "session_started", native_thread_id: "native-1" } }),
          ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "tool_call_started", call_id: "c1", name: "Edit", input: { bytes: 10 } } }),
          ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "tool_call_completed", call_id: "c1", is_error: false, output: { bytes: 2 } } }),
          ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "usage_updated", input_tokens: 4, output_tokens: 1 } }),
          ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "rate_limit_observed", status: "allowed", window_id: "session", utilization: 0.25 } }),
        ]
      : []),
    ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "steer_delivered", message_id: "one" } }),
    ev("PROVIDER_RUN.TURN.STREAMED", { event: { type: "turn_finished", consumed_steers: ["one"], result: { output: "Updated the plan" } } }),
    ev("SUBTHREAD.STEER.SUBMITTED", { ...stage, steerEventId: "one", text: "Include tests" }),
  ];
  const run = (old: boolean) => {
    const s = live();
    applyStoredEvents(s, turn(old), false, []);
    return s;
  };
  const older = run(true);
  const newer = run(false);
  expect(older.threads["p"]).toMatchObject([{ agentReply: "Updated the plan" }]);
  expect(older.threads).toEqual(newer.threads);
  expect(older.steerReceipts).toEqual(newer.steerReceipts);
  expect(older.quota).toEqual(newer.quota);
  expect(older.accounts).toEqual(newer.accounts);
});

it("keeps both review rounds under plain numbered conversation titles", () => {
  const s = live();
  const titles = ["Accept the review", "Accept the second review"];
  applyStoredEvents(s, titles.map((title, round) => ev("LAWH.DECISION.PUBLISHED", {
    decisionId: `task-review-${round}`, title, projectId: "work", source: "task", taskKind: "acceptance", revision: 1,
  })), false, []);
  expect(s.threads["work"]?.map(item => item.kind === "decision" && item.title)).toEqual([
    "Review 1 of the change",
    "Review 2 of the change",
  ]);
});

it("shows an agent's question in its own project with the agent's options", () => {
  const s = live();
  applyStoredEvents(s, [ev("LAWH.DECISION.PUBLISHED", {
    decisionId: "task-help-1", title: "The developer agent needs your help", summary: "Which retry count should I use?",
    projectId: "proj-a", source: "task", taskKind: "help", revision: 1,
    options: [
      { id: "option_1", label: "Proceed with the reset", votes: 0, recommended: false },
      { id: "option_2", label: "Skip it", votes: 0, recommended: false },
      { id: "request_revision", label: "Reply in your own words", votes: 0, recommended: false },
      { id: "reject", label: "Tell it to stop", votes: 0, recommended: false },
    ],
  })], false, []);
  const d = s.decisions.find((x) => x.id === "task-help-1");
  expect(d).toMatchObject({ projectId: "proj-a", taskKind: "help", status: "pending" });
  expect(d?.options.map((o) => o.id)).toEqual(["option_1", "option_2", "request_revision", "reject"]);
  expect(s.decisions.filter((x) => x.projectId === "proj-b")).toHaveLength(0);
});

describe("a limits wait as it stands now", () => {
  it("prefers the accounts' live reset times and skips disabled or removed accounts", async () => {
    const { limitsWaitNow } = await import("./projection");
    const w = { accounts: ["GLM Work", "Old"], accountIds: ["glm", "old"], resumesAt: 100, canAutoCheck: true };
    const accounts = [
      { id: "glm", status: "exhausted", limit: { resetsAt: 500, canAutoCheck: true } },
      { id: "old", status: "removed", limit: { resetsAt: 50, canAutoCheck: true } },
    ];
    expect(limitsWaitNow(w, accounts)).toMatchObject({ resumesAt: 500, canAutoCheck: true });
    const silent = [{ id: "glm", status: "exhausted", checkEnabled: true, limit: { resetsAt: null, canAutoCheck: false } }];
    expect(limitsWaitNow(w, silent)).toMatchObject({ resumesAt: null, canAutoCheck: false });
    // No live reading yet: the event's own time stands.
    expect(limitsWaitNow(w, [])).toEqual(w);
  });
});

describe("an account appended to the saved roles", () => {
  it("bumps the Roles page and the notice once per batch", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED", { instance_id: "claude-3", work_roles: ["developer"] }),
        ev("PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED", { instance_id: "codex", work_roles: ["tester"] }),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "roles.appended")).toEqual([{ type: "roles.appended" }]);
  });
});

describe("review of #789: chat questions in the live projection", () => {
  it("does not raise attention for an answered question when history is replayed", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(s, [
      ev("ORC.MESSAGE.APPENDED", { projectId: "shop", author: "orc", text: "Which column?", messageId: "q", asks: true }),
      ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", author: "user", text: "Name.", messageId: "a" }),
    ], true, fx);
    expect(s.projects[0]?.pendingQuestion).toBeUndefined();
    // A launch that replays a chat with one old, answered question must not pop the Lawh pane open.
    expect(fx.filter((e) => e.type === "attention")).toEqual([]);
  });

  it("keeps a question that was asked beside a start the daemon still lists as open when that run ends", () => {
    // `tamma inbox` (open_questions in tamma-cli/src/chat.rs) keeps a chat.ask open until the person
    // writes again. Same turn as a workflow.start is not a link between the question and the run.
    const s = live();
    applyStoredEvents(s, [
      ev("ORC.MESSAGE.APPENDED", { projectId: "shop", inReplyTo: "user", messageId: "q", text: "Which colour theme next?", asks: true }),
      ev("WORKFLOW.RUN.STARTED", { project_id: "shop", workflow_id: "work" }),
      ev("ORC.TOOL.COMPLETED", { projectId: "shop", messageId: "user", tool: "workflow.start", workflowId: "work" }),
    ], false, []);
    applyStoredEvents(s, [ev("WORKFLOW.RUN.CANCELLED", { workflow_id: "work" })], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Which colour theme next?");
  });
});

describe("review of #789 round 2: parity with open_questions in tamma-cli/src/chat.rs", () => {
  // `open_questions` closes a question only on a later ORC.MESSAGE.SUBMITTED for the project
  // (payload.projectId). `tamma inbox` lists the question until then.
  const openQuestion = () => {
    const s = live();
    applyStoredEvents(s, [
      ev("ORC.TRIGGER.RECEIVED", { projectId: "shop", messageId: "wakeA", workflowId: "A", kind: "run.asks" }),
      ev("ORC.MESSAGE.APPENDED", { projectId: "shop", inReplyTo: "wakeA", messageId: "q", text: "Proceed?", asks: true }),
    ], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Proceed?");
    return s;
  };

  it("does not close run A's question when another wake answers a different run (workflow.answer carries no workflowId)", () => {
    const s = openQuestion();
    applyStoredEvents(s, [
      ev("ORC.TRIGGER.RECEIVED", { projectId: "shop", messageId: "wakeB", workflowId: "B", kind: "run.failed" }),
      ev("DEVRUN.RUN.ANSWERED", { projectId: "shop", runId: "d-b", workId: "B", waitId: "w", choice: "retry", answeredBy: "orchestrator" }),
      ev("ORC.TOOL.COMPLETED", { projectId: "shop", messageId: "wakeB", tool: "workflow.answer", workflowId: null }),
    ], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Proceed?");
  });

  it("keeps the question when the daemon's DEVRUN.RUN.ANSWERED answers the run it was asked about (only a later ORC.MESSAGE.SUBMITTED closes it)", () => {
    const s = openQuestion();
    applyStoredEvents(s, [
      ev("DEVRUN.RUN.ANSWERED", { projectId: "shop", runId: "d-a", workId: "A", waitId: "w", choice: "retry", answeredBy: "orchestrator" }),
    ], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Proceed?");
  });

  it.each([
    ["the run it was asked about ends", () => ev("WORKFLOW.RUN.CANCELLED", { workflow_id: "A", project_id: "shop" })],
    ["the Orchestrator calls workflow.ask_person for that run", () => ev("ORC.TOOL.COMPLETED", { projectId: "shop", messageId: "wakeC", tool: "workflow.ask_person", workflowId: "A" })],
    ["its wake is interrupted by a restart", () => ev("ORC.TRIGGER.INTERRUPTED", { projectId: "shop", messageId: "wakeA" })],
    ["a released held ask reaches the person as a card", () => ev("DEVRUN.RUN.WAITING", { projectId: "shop", runId: "d-a", workId: "A", waitId: "w", askedBy: "orchestrator" })],
  ])("keeps the question `tamma inbox` still lists when %s", (_name, event) => {
    const s = openQuestion();
    applyStoredEvents(s, [event()], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Proceed?");
  });

  it("ignores a submission that has no payload projectId, as open_questions does (no emitter sends only the tag)", () => {
    const s = openQuestion();
    const reply = ev("ORC.MESSAGE.SUBMITTED", { text: "Yes", messageId: "m" });
    reply.tags = [{ key: "projectId", value: "shop" }] as StoredEvent["tags"];
    applyStoredEvents(s, [reply], false, []);
    expect(s.projects[0]?.pendingQuestion?.text).toBe("Proceed?");
  });

  it("closes the question on any submission for the project, text or not, as open_questions does", () => {
    const s = openQuestion();
    applyStoredEvents(s, [ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", messageId: "m" })], false, []);
    expect(s.projects[0]?.pendingQuestion).toBeUndefined();
  });

  it("applies seq-0 bootstrap events on reset without blocking subsequent tail events", () => {
    const s = initialDaemonState();
    const bootstrapEv = (id: string, type: string, payload: Record<string, unknown>): StoredEvent => ({
      ...ev(type, payload, "0"),
      event_id: id,
    });
    const batch: StoredEvent[] = [
      bootstrapEv("bootstrap:project:p-old", "PROJECT.REGISTRATION.RECORDED", {
        projectId: "p-old",
        name: "Old Project",
        registered: true,
        repoPath: "/tmp/old",
      }),
      bootstrapEv("bootstrap:project:p-tail-removed", "PROJECT.REGISTRATION.RECORDED", {
        projectId: "p-tail-removed",
        name: "Soon Gone",
        registered: true,
      }),
      bootstrapEv("bootstrap:workflow:wf-open", "WORKFLOW.RUN.STARTED", {
        project_id: "p-old",
        workflow_id: "wf-open",
        definition_id: "implement",
        title: "Open run",
      }),
      bootstrapEv("bootstrap:workflow-wait:wf-open", "WORKFLOW.RUN.WAITING", {
        project_id: "p-old",
        workflow_id: "wf-open",
      }),
      ev("PROJECT.REGISTRATION.REMOVED", { projectId: "p-tail-removed" }, "5001"),
    ];
    applyStoredEvents(s, batch, true, []);
    expect(s.projects.map((p) => p.id)).toEqual(["p-old"]);
    expect(s.projects[0]?.name).toBe("Old Project");
    expect(s.workflowRuns["wf-open"]?.status).toBe("waiting");
    expect(s.lastSeq).toBe("5001");
    // Bootstrap events are synthetic seeds and do not pollute the raw DCB log.
    expect(s.dcb.map((e) => e.seq)).toEqual(["5001"]);
  });

  it("projects THREAD.NOTICE.RECORDED for no_sandbox and project_settings_left_out in English and Arabic", () => {
    for (const locale of ["en", "ar"] as const) {
      i18n.setLocale(locale);
      const s = live();
      const reasons = ["unsupported_os", "startup_failed", "tool_unsupported", "turn_setup_failed"] as const;
      applyStoredEvents(
        s,
        [
          ...reasons.map((reason, idx) =>
            ev(
              "THREAD.NOTICE.RECORDED",
              {
                threadId: "t-root",
                projectId: "p1",
                messageId: `ns-${reason}`,
                kind: "no_sandbox",
                reason,
                asksBeforeActions: true,
                text: "fallback",
              },
              String(10 + idx),
            ),
          ),
          ev(
            "THREAD.NOTICE.RECORDED",
            {
              threadId: "t-root",
              projectId: "p1",
              messageId: "ns-tool-no-approval",
              kind: "no_sandbox",
              reason: "tool_unsupported",
              asksBeforeActions: false,
              text: "fallback",
            },
            "19",
          ),
          ev(
            "THREAD.NOTICE.RECORDED",
            {
              threadId: "t-root",
              projectId: "p1",
              messageId: "ps-1",
              kind: "project_settings_left_out",
              files: [".mcp.json", ".claude/settings.local.json"],
              hasParentMcp: false,
              hasLocalClaudeMcp: false,
              hasClaudeMdImports: false,
              text: "fallback",
            },
            "20",
          ),
          ev(
            "THREAD.NOTICE.RECORDED",
            {
              threadId: "t-root",
              projectId: "p1",
              messageId: "ps-2",
              kind: "project_settings_left_out",
              files: ["a parent folder's .mcp.json"],
              hasParentMcp: true,
              hasLocalClaudeMcp: true,
              hasClaudeMdImports: true,
              text: "fallback",
            },
            "21",
          ),
        ],
        false,
        [],
      );
      const msgs = (s.threads["p1"] ?? []).filter((x) => x.kind === "message");
      for (const reason of reasons) {
        expect(msgs.find((m) => m.id === `ns-${reason}`)?.text).toBe(
          i18n.t(`threadNotice.noSandbox.${reason}`),
        );
      }
      expect(msgs.find((m) => m.id === "ns-tool-no-approval")?.text).toBe(
        i18n.t("threadNotice.noSandbox.toolNoApproval"),
      );
      expect(msgs.find((m) => m.id === "ps-1")?.text).toBe(
        i18n.t("threadNotice.projectSettingsLeftOut", { files: ".mcp.json, .claude/settings.local.json" }),
      );
      expect(msgs.find((m) => m.id === "ps-2")?.text).toBe(
        [
          i18n.t("threadNotice.projectSettingsLeftOut", { files: "a parent folder's .mcp.json" }),
          i18n.t("threadNotice.projectSettingsLeftOut.parentMcp"),
          i18n.t("threadNotice.projectSettingsLeftOut.localMcp"),
          i18n.t("threadNotice.projectSettingsLeftOut.claudeMdImports"),
        ].join(" "),
      );
    }
    i18n.setLocale("en");
  });
});
