import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../ipc/daemon-ops";
import { TransportError } from "../ipc/transport";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "../stores/projection";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState, type Effect } from "../stores/reducer";
import { en } from "../i18n/catalog.en";
import { normalizeDetail, normalizeRun, normalizeRuns, requirements } from "./requirements.svelte";

const waiting = {
  run_id: "req-1",
  project_id: "shop",
  thread_id: "orc:shop",
  status: "active",
  phase: "human",
  stage: "ask",
  round: 2,
  max_rounds: 3,
  waiting_for_you: true,
  origin: "chat",
  title: "Export invoices",
  last_error: null,
  started_at_ms: 1000,
  updated_at_ms: 2000,
  wait: {
    wait_id: "w-ask-2",
    stage_id: "ask",
    kind: "question",
    question: "Tamma has questions.",
    options: [{ id: "answer", label: "Answer" }, { id: "proceed", label: "Proceed" }, { id: "bad id!", label: "x" }],
    questions: [
      { id: "q-1", text: "Who can export?", options: ["Admins", "Everyone"] },
      { id: "", text: "no id" },
      { id: "q-2", text: "" },
    ],
    expires_at_ms: 9000,
  },
};

describe("requirements payloads", () => {
  it("reads a waiting run and drops what does not fit", () => {
    const run = normalizeRun(waiting)!;
    expect(run).toMatchObject({ runId: "req-1", projectId: "shop", stage: "ask", round: 2, waitingForYou: true, title: "Export invoices" });
    expect(run.wait?.waitId).toBe("w-ask-2");
    expect(run.wait?.options.map((o) => o.id)).toEqual(["answer", "proceed"]);
    expect(run.wait?.questions).toEqual([{ id: "q-1", text: "Who can export?", options: ["Admins", "Everyone"] }]);
  });

  it("drops repeated question ids, suggestions and held messages (keyed lists need unique keys)", () => {
    const d = normalizeDetail({
      ...waiting,
      wait: { ...waiting.wait, questions: [
        { id: "q-1", text: "Who?", options: ["Admins", " Admins ", "Everyone", "Admins"] },
        { id: "q-1", text: "Again?" },
      ] },
      held_messages: [{ message_id: "m-1", text: "a" }, { message_id: "m-1", text: "b" }],
    })!;
    expect(d.wait?.questions).toEqual([{ id: "q-1", text: "Who?", options: ["Admins", "Everyone"] }]);
    expect(d.heldMessages).toEqual([{ messageId: "m-1", text: "a", tammaAsked: false }]);
  });

  it("refuses rows without ids and falls back on unknown stages", () => {
    expect(normalizeRun({ project_id: "shop" })).toBeNull();
    expect(normalizeRun({ run_id: "../etc", project_id: "shop" })).toBeNull();
    expect(normalizeRun({ run_id: "req-2", project_id: "shop", stage: "<script>" })?.stage).toBe("assess");
    expect(normalizeRuns({ runs: [waiting, { nope: 1 }, "x"] }).map((r) => r.runId)).toEqual(["req-1"]);
    expect(normalizeRuns(null)).toEqual([]);
  });

  it("reads the detail: answers, the document and held messages", () => {
    const d = normalizeDetail({
      ...waiting,
      questions: waiting.wait.questions,
      answers: [{ round: 1, answers: [{ question_id: "q-1", answer: "Admins" }], note: null }],
      document: "# Requirements",
      assumption_reason: "round_cap",
      held_messages: [
        { message_id: "m-1", text: "Also a date filter?" },
        { message_id: "m-2", text: "npm test", tamma_asked: true },
        { message_id: "m-3", text: "x", tamma_asked: "yes" },
        { message_id: "", text: "dropped" },
      ],
    })!;
    expect(d.answers[0]!.answers[0]).toEqual({ questionId: "q-1", answer: "Admins" });
    expect(d.document).toBe("# Requirements");
    expect(d.assumptionReason).toBe("round_cap");
    // Only a real `true` says the message may reply to Tamma's open question.
    expect(d.heldMessages).toEqual([
      { messageId: "m-1", text: "Also a date filter?", tammaAsked: false },
      { messageId: "m-2", text: "npm test", tammaAsked: true },
      { messageId: "m-3", text: "x", tammaAsked: false },
    ]);
  });
});

describe("requirements store", () => {
  afterEach(() => {
    requirements.reset();
    vi.restoreAllMocks();
  });

  function fake(): DaemonOp[] {
    const sent: DaemonOp[] = [];
    vi.spyOn(daemon, "request").mockImplementation((async (_command: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      switch (args.op.op) {
        case "requirements_list":
        case "requirements_resume":
          return { runs: [waiting] };
        case "requirements_get":
          return { ...waiting, questions: [], answers: [], held_messages: [] };
        default:
          return {};
      }
    }) as never);
    return sent;
  }

  it("resumes each thread once per tammad instance, and again after tammad restarts", async () => {
    const sent = fake();
    await requirements.connected("store-1:100");
    await requirements.resume("shop");
    await requirements.resume("shop");
    await requirements.connected("store-1:100");
    const resumes = () => sent.filter((o) => o.op === "requirements_resume");
    expect(resumes()).toEqual([{ op: "requirements_resume" }, { op: "requirements_resume", project_id: "shop" }]);
    expect(requirements.inProject("shop").map((r) => r.runId)).toEqual(["req-1"]);
    expect(requirements.inProject("other")).toEqual([]);
    // A restarted tammad (new pid) is a new instance.
    await requirements.connected("store-1:200");
    await requirements.resume("shop");
    expect(resumes()).toHaveLength(4);
  });

  it("an older list answer never overwrites a newer one", async () => {
    const replies: ((v: unknown) => void)[] = [];
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      if (args.op.op === "requirements_list") return new Promise((resolve) => replies.push(resolve));
      return { ...waiting, questions: [], answers: [], held_messages: [] };
    }) as never);
    const older = requirements.refresh();
    const newer = requirements.refresh();
    replies[1]!({ runs: [] });
    await newer;
    replies[0]!({ runs: [waiting] });
    await older;
    expect(requirements.runs).toEqual([]);
  });

  it("keeps an ended run that still holds a message, and lists only open ones in the sidebar sense", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      if (args.op.op === "requirements_list") return { runs: [{ ...waiting, status: "completed", waiting_for_you: false, wait: null, held_count: 1 }, { ...waiting, run_id: "req-9", status: "cancelled", held_count: 0 }] };
      return { ...waiting, questions: [], answers: [], held_messages: [] };
    }) as never);
    await requirements.refresh();
    expect(requirements.inProject("shop").map((r) => r.runId)).toEqual(["req-1"]);
  });

  it("includes waiting runs on flow sub-threads (wf-...) in the project thread immediately", async () => {
    const flowSubthread = {
      ...waiting,
      run_id: "req-flow",
      project_id: "shop",
      thread_id: "wf-01a29de0-1234",
      work_workflow_id: "wf-01a29de0-1234",
      waiting_for_you: true,
    };
    const foreignThread = {
      ...waiting,
      run_id: "req-foreign",
      project_id: "shop",
      thread_id: "orc:elsewhere",
    };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      if (args.op.op === "requirements_list") return { runs: [flowSubthread, foreignThread] };
      return { ...flowSubthread, questions: [], answers: [], held_messages: [] };
    }) as never);
    await requirements.refresh();
    expect(requirements.inProject("shop").map((r) => r.runId)).toEqual(["req-flow"]);
    expect(requirements.inProject("other")).toEqual([]);
  });

  it("sends trimmed answers with a command id, and nothing empty", async () => {
    const sent = fake();
    await requirements.refresh();
    const run = requirements.runs[0]!;
    const ok = await requirements.respond(run, "answer", {
      answers: [{ questionId: "q-1", answer: "  Admins  " }, { questionId: "q-2", answer: "   " }],
      note: " ",
    });
    expect(ok).toBe(true);
    const respond = sent.find((o) => o.op === "requirements_respond") as Extract<DaemonOp, { op: "requirements_respond" }>;
    expect(respond).toMatchObject({ run_id: "req-1", wait_id: "w-ask-2", choice: "answer", answers: [{ question_id: "q-1", answer: "Admins" }] });
    expect(respond.note).toBeUndefined();
    expect(respond.command_id).toMatch(/^[0-9a-f-]{36}$/);
  });

  it("shows a refusal in plain words and keeps the run", async () => {
    fake();
    await requirements.refresh();
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("These questions were already answered."));
    expect(await requirements.cancel("req-1")).toBe(false);
    expect(requirements.error).toBe("requirements.error.failed");
    expect(requirements.runs).toHaveLength(1);
  });

  it("says why in the person's words: Tamma moved on, the message was handled, or Tamma cannot be reached", async () => {
    fake();
    await requirements.refresh();
    const request = vi.spyOn(daemon, "request");
    request.mockRejectedValueOnce(new TransportError("DAEMON.CONFLICT", "Tamma is no longer waiting for this answer."));
    expect(await requirements.cancel("req-1")).toBe(false);
    expect(requirements.error).toBe("requirements.error.moved");
    request.mockRejectedValueOnce(new TransportError("WORKFLOW.HELD_MESSAGE_GONE", "No held message with that id."));
    expect(await requirements.route("req-1", "m-1", "dismiss")).toBe(false);
    expect(requirements.error).toBe("requirements.error.handled");
    for (const code of ["DAEMON.CLOSED", "DAEMON.TIMEOUT", "DAEMON.IO", "DAEMON.NOT_CONNECTED", "DAEMON.EXITING", "DAEMON.RESTART_FAILED", "DAEMON.BAD_ENDPOINT"]) {
      request.mockRejectedValueOnce(new TransportError(code, "raw"));
      expect(await requirements.cancel("req-1")).toBe(false);
      expect(requirements.error).toBe("requirements.error.unreachable");
    }
  });
});

describe("requirements projection", () => {
  function ev(type: string, payload: Record<string, unknown>, seq: string): StoredEvent {
    return { seq, event_id: `e-${seq}`, type, schema_version: 1, recorded_at: "2026-12-03T10:00:00Z", correlation_id: `c-${seq}`, payload, tags: [] };
  }

  it("refreshes the runs on requirements events, and shows a placeholder for an answer sent in chat", () => {
    const s = initialDaemonState();
    applyStoredEvents(s, [], true, []);
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("REQUIREMENTS.RUN.STARTED", { projectId: "shop", runId: "req-1" }, "1"),
        ev("REQUIREMENTS.RUN.WAITING", { projectId: "shop", runId: "req-1", waitId: "w-1", kind: "question", questions: 2 }, "2"),
        ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", author: "you", requirementsRunId: "req-1" }, "3"),
        ev("ORC.MESSAGE.SUBMITTED", { projectId: "shop", author: "you", text: "A new request" }, "4"),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "requirements.refresh")).toHaveLength(3);
    const texts = (s.threads["shop"] ?? []).map((m) => (m.kind === "message" ? m.text : m.kind));
    expect(texts).toEqual([en["requirements.thread.sentAnswer"], "A new request"]);
  });
});
