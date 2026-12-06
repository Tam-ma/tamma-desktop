import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultServerProfile } from "@tamma/document-contracts";
import type { ConnectionInfo, EventSink, Transport } from "../ipc/transport";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import type { CommandName } from "../ipc/types";
import { DaemonStore } from "./daemon.svelte";
import { FRAME_MS } from "./batcher";

class FakeTransport implements Transport {
  readonly name = "fake";
  sink: EventSink | null = null;
  subscribeCalls = 0;
  unsubscribed = 0;
  requests: CommandName[] = [];

  async connect(): Promise<ConnectionInfo> {
    const p = defaultServerProfile({ capabilities: ["event.subscribe"] });
    return {
      source: "tammad",
      native: false,
      note: "fake",
      daemonStatus: null,
      handshake: {
        outcome: "accepted",
        protocol: p.protocol,
        contracts: p.contracts,
        encoding: "json",
        maxFrameBytes: p.maxFrameBytes,
        capabilities: ["event.subscribe"],
        daemon: { version: "9.9.9", instanceId: "fake" },
      },
    };
  }
  async subscribe(sink: EventSink) {
    this.subscribeCalls += 1;
    this.sink = sink;
    return () => {
      this.unsubscribed += 1;
      this.sink = null;
    };
  }
  async request(command: CommandName): Promise<never> {
    this.requests.push(command);
    return { commandId: "c1", state: "committed" } as never;
  }
  close(): void {}
}

describe("DaemonStore (singleton multiplexed IPC store)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("shows the dial returned by policy readback, including a concurrent update and v2 dial summary", async () => {
    const store = new DaemonStore();
    const dialSummary = [
      { actionClass: "fs.write", label: "Edit project files", at: 25 },
      { actionClass: "deploy.production", label: "Deploy to production", at: null },
    ];
    const rpc = vi
      .spyOn(store, "call")
      .mockResolvedValueOnce({ value: 84 })
      .mockResolvedValueOnce({ value: 86, dial_summary: dialSummary });
    expect(await store.setAutonomy(84, "welcome")).toBe(86);
    expect(store.state.autonomy).toBe(86);
    expect(store.state.actionCatalog).toEqual(dialSummary);
    expect(rpc.mock.calls).toEqual([[{op:"governance_dial_set", value:84, surface:"welcome"}], [{op:"governance_dial_get"}]]);
  });

  it("rejects a daemon validation error before writing settings", async () => {
    const store = new DaemonStore();
    const rpc = vi.spyOn(store, "call").mockResolvedValue({
      valid:false, diagnostics:[{severity:"error", path:"config.studio.switching.failoverAtPct", message:"invalid threshold"}],
    });
    await expect(store.applyConfig(store.state.config, 0, "[switching]\nfailover_at_pct = 90")).rejects.toThrow("L2");
    expect(rpc).toHaveBeenCalledTimes(1);
  });

  it("opens exactly one subscription even when started repeatedly", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await Promise.all([store.start(t), store.start(t), store.start(t)]);
    expect(t.subscribeCalls).toBe(1);
    expect(store.subscriptionCount).toBe(1);
    expect(store.connection).toMatchObject({ phase: "connected", daemonVersion: "9.9.9" });
    store.stop();
    expect(t.unsubscribed).toBe(1);
    expect(store.subscriptionCount).toBe(0);
  });

  it("batches a burst of events into one reactive apply per frame", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    for (let i = 0; i < 50; i++) {
      t.sink?.({ kind: "subthread.line", subThreadId: "st-astra", line: { id: `x${i}`, who: "agent", text: "", at: 0 } });
    }
    expect(store.state.applied).toBe(0); // nothing applied until the frame closes
    vi.advanceTimersByTime(FRAME_MS);
    expect(store.state.applied).toBe(51);
    expect(store.batchStats.batches).toBe(1);
    store.stop();
  });

  it("derives the dock's active vs Done sub-threads for the selected project", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    store.flushNow();
    expect(store.activeSubThreads.map((s) => s.agent)).toEqual(["astra", "kimi", "claude"]);
    expect(store.doneSubThreads).toHaveLength(2);
    expect(store.completedProjects.map((p) => p.id)).toEqual(["tamma-cli-v1"]);
    store.stop();
  });

  it("forwards effects to listeners after each batch", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    const seen = vi.fn();
    store.onEffect(seen);
    await store.start(t);
    t.sink?.({ kind: "preview.started", preview: { url: "http://localhost:5173", port: 5173, status: "ready" } });
    store.flushNow();
    expect(seen).toHaveBeenCalledWith({ type: "attention", tab: "browser" });
    store.stop();
  });

  it("routes workflow input to the exact live session, then mirrors the accepted message", async () => {
    const store = new DaemonStore();
    const request = vi.spyOn(store, "request").mockResolvedValueOnce({ turns: [
      { turn_id: "ended", project_id: "p", sub_thread_id: "wf:plan", status: "completed" },
      { turn_id: "running", project_id: "p", sub_thread_id: "wf:plan", status: "running" },
    ] }).mockResolvedValueOnce({ queued: true }).mockResolvedValueOnce({ mirrored: true });
    const sub = { id: "wf:plan", projectId: "p", workflowStage: true, title: "Plan", agent: "planner", status: "running" as const, lines: [] };
    await store.steerSubThread(sub, "hello");
    expect(request.mock.calls).toEqual([
      ["daemon_call", { op: { op: "provider_turn_list" } }],
      ["daemon_call", { op: { op: "provider_turn_steer", turn_id: "running", input: "hello" } }],
      ["daemon_call", { op: { op: "orc_steer_mirror", project_id: "p", sub_thread_id: "wf:plan", text: "hello" } }],
    ]);
  });

  it("reports a consumed steer as delivered and a boundary message as queued", async () => {
    const store = new DaemonStore();
    const request = vi.spyOn(store, "request");
    const sub = { id: "child", projectId: "p", title: "Plan", agent: "planner", status: "running" as const, lines: [] };
    request.mockResolvedValueOnce({message_id:"one",delivered:true}).mockResolvedValueOnce({});
    expect(await store.steerSubThread(sub,"first")).toBe("Delivered.");
    request.mockResolvedValueOnce({message_id:"two",mode:"queue"}).mockResolvedValueOnce({});
    expect(await store.steerSubThread(sub,"second")).toBe("Queued for the agent.");
  });

  it("does not mirror a failed thread delivery", async () => {
    const store = new DaemonStore();
    const request = vi.spyOn(store, "request").mockRejectedValue(new Error("offline"));
    const sub = { id: "child", projectId: "p", title: "Plan", agent: "planner", status: "running" as const, lines: [] };
    await expect(store.steerSubThread(sub, "hello")).rejects.toThrow("offline");
    expect(request.mock.calls).toEqual([["daemon_call", { op: { op: "thread_send", thread_id: "child", text: "hello" } }]]);
  });

  it("preserves the first and subsequent messages of a new conversation through the real reactive $state store", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "tammad.events", reset: true, highWater: "0", events: [] });
    store.flushNow();

    // Path 1: live DCB stream (projection.ts:pushThread — ORC.MESSAGE.SUBMITTED -> ORC.MESSAGE.APPENDED)
    expect(store.state.threads["fresh"]).toBeUndefined();
    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "1",
      events: [
        {
          seq: "1",
          event_id: "e-1",
          type: "ORC.MESSAGE.SUBMITTED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:00Z",
          correlation_id: "c-1",
          payload: { projectId: "fresh", text: "Fix pageCount bug", author: "you" },
          tags: [],
        },
      ],
    });
    store.flushNow();
    expect(store.state.activeProjectId).toBe("fresh");
    expect(store.activeThread.map((m) => (m.kind === "message" ? `${m.role}:${m.text}` : m.kind))).toEqual([
      "user:Fix pageCount bug",
    ]);

    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "2",
      events: [
        {
          seq: "2",
          event_id: "e-2",
          type: "ORC.MESSAGE.APPENDED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:07Z",
          correlation_id: "c-1",
          payload: { projectId: "fresh", text: "I will inspect the test suite.", author: "Tamma" },
          tags: [],
        },
      ],
    });
    store.flushNow();
    expect(store.activeThread.map((m) => (m.kind === "message" ? `${m.role}:${m.text}` : m.kind))).toEqual([
      "user:Fix pageCount bug",
      "orc:I will inspect the test suite.",
    ]);

    // Path 2: reducer.ts:threadFor (orc.item on a brand-new thread with no array yet)
    t.sink?.({
      kind: "project.upsert",
      project: {
        id: "fresh-direct",
        name: "Fresh Direct",
        scratch: false,
        branch: null,
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    });
    store.flushNow();
    store.selectProject("fresh-direct");
    expect(store.state.threads["fresh-direct"]).toBeUndefined();
    expect(store.activeThread).toEqual([]);

    t.sink?.({
      kind: "orc.item",
      projectId: "fresh-direct",
      item: {
        kind: "message",
        id: "m-1",
        role: "user",
        author: "you",
        text: "First direct message",
        at: 1000,
        streaming: false,
      },
    });
    store.flushNow();
    expect(store.activeThread.map((m) => (m.kind === "message" ? `${m.role}:${m.text}` : m.kind))).toEqual([
      "user:First direct message",
    ]);

    t.sink?.({
      kind: "orc.item",
      projectId: "fresh-direct",
      item: {
        kind: "message",
        id: "m-2",
        role: "orc",
        author: "Tamma",
        text: "Second direct reply",
        at: 2000,
        streaming: false,
      },
    });
    store.flushNow();
    expect(store.activeThread.map((m) => (m.kind === "message" ? `${m.role}:${m.text}` : m.kind))).toEqual([
      "user:First direct message",
      "orc:Second direct reply",
    ]);

    // Path 3: reducer.ts:threadFor + addUnread (first agent inbound message on a background project)
    expect(store.state.threads["fresh-bg"]).toBeUndefined();
    expect(store.state.unreadAgentMessages["fresh-bg"]).toBeUndefined();
    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "3",
      events: [
        {
          seq: "3",
          event_id: "e-3",
          type: "THREAD.MESSAGE.QUEUED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:10Z",
          correlation_id: "c-2",
          payload: {
            threadId: "t-bg",
            projectId: "fresh-bg",
            messageId: "bg-1",
            senderKind: "agent",
            senderThreadId: "t-sender",
            senderThreadTitle: "Planner",
            text: "First background note",
          },
          tags: [],
        },
      ],
    });
    store.flushNow();
    expect(store.state.threads["fresh-bg"]?.map((m) => (m.kind === "message" ? m.text : m.kind))).toEqual([
      "First background note",
    ]);
    expect(store.state.unreadAgentMessages["fresh-bg"]?.length).toBe(1);

    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "4",
      events: [
        {
          seq: "4",
          event_id: "e-4",
          type: "THREAD.MESSAGE.QUEUED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:11Z",
          correlation_id: "c-2",
          payload: {
            threadId: "t-bg",
            projectId: "fresh-bg",
            messageId: "bg-2",
            senderKind: "agent",
            senderThreadId: "t-sender",
            senderThreadTitle: "Planner",
            text: "Second background note",
          },
          tags: [],
        },
      ],
    });
    store.flushNow();
    expect(store.state.threads["fresh-bg"]?.map((m) => (m.kind === "message" ? m.text : m.kind))).toEqual([
      "First background note",
      "Second background note",
    ]);
    expect(store.state.unreadAgentMessages["fresh-bg"]?.length).toBe(2);
    store.stop();
  });

  it("counts PROVIDER_RUN.FINISH.SUCCEEDED rows with empty model names in reactive usage state", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "tammad.events", reset: true, highWater: "0", events: [] });
    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "1",
      events: [
        {
          seq: "1",
          event_id: "u-1",
          type: "PROVIDER_RUN.FINISH.SUCCEEDED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:00Z",
          correlation_id: "c-u1",
          payload: {
            workflowId: "wf-1",
            accountId: "claude:default",
            model: "",
            usage: {
              input_tokens: 28,
              output_tokens: 4520,
              cached_input_tokens: 334000,
              cache_write_input_tokens: 61000,
              reasoning_tokens: 0,
            },
          },
          tags: [],
        },
      ],
    });
    store.flushNow();
    expect(store.state.usage).toHaveLength(1);
    expect(store.state.usage[0]).toMatchObject({
      provider: "claude",
      account: "claude:default",
      model: "Default model",
      input: 28,
      output: 4520,
      cacheRead: 334000,
      cacheWrite: 61000,
    });
    store.stop();
  });

  it("sends orc messages as commands rather than optimistic rows", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    store.flushNow();
    const before = store.activeThread.length;
    const request = vi.spyOn(store, "request");
    await store.sendOrc("hello");
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "orc_chat", project_id: store.state.activeProjectId, text: "hello" } });
    expect(t.requests).toEqual(["daemon_call"]);
    expect(store.activeThread.length).toBe(before);
    store.stop();
  });
});

// A test command card arrives through events without its commands (they stay on this computer)
// and reads them from the task inbox: a roombook-shaped project (start, test and lint scripts).
describe("A test command card's commands", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  type Op = { op: string; state?: string; workflow_id?: string; task_id?: string };
  const ROOMBOOK = [["npm", "run", "test"], ["npm", "run", "lint"]];

  function task(id: string, project: string, over: Record<string, unknown> = {}) {
    return {
      task_id: id,
      kind: "test_command",
      state: "pending",
      revision: 1,
      project_id: project,
      workflow_id: `test-command:${project}`,
      title: "Which command checks work in this project?",
      summary: "Tamma checks its work by running this project's tests. Confirm the command it found, edit it, or decline: runs then end not done.",
      created_at: "2026-12-03T22:11:58.914Z",
      subject: { kind: "test_command", candidates: ROOMBOOK },
      ...over,
    };
  }

  let seq = 0;
  function published(id: string, project: string) {
    seq += 1;
    return {
      seq: String(seq),
      event_id: `e-${seq}`,
      type: "LAWH.DECISION.PUBLISHED",
      schema_version: 1,
      recorded_at: "2026-12-03T22:11:58.914Z",
      correlation_id: `c-${seq}`,
      payload: {
        decisionId: id,
        projectId: project,
        title: "Which command checks work in this project?",
        summary: "Confirm the command it found, edit it, or decline.",
        source: "task",
        taskKind: "test_command",
        revision: 1,
        workflowId: `test-command:${project}`,
        subject: { kind: "test_command" },
        options: [{ id: "accept", label: "Confirm" }, { id: "request_revision", label: "Edit" }, { id: "reject", label: "Decline" }],
      },
      tags: [],
    };
  }
  function locked(id: string) {
    seq += 1;
    return {
      seq: String(seq),
      event_id: `e-${seq}`,
      type: "LAWH.DECISION.LOCKED",
      schema_version: 1,
      recorded_at: "2026-12-03T22:12:30.000Z",
      correlation_id: `c-${seq}`,
      payload: { decisionId: id, optionId: "reject" },
      tags: [],
    };
  }

  /** A transport whose daemon calls a test scripts. */
  class Scripted extends FakeTransport {
    ops: Op[] = [];
    constructor(private readonly answer: (op: Op) => unknown) {
      super();
    }
    override async request(command: CommandName, args?: unknown): Promise<never> {
      const op = (args as { op?: Op } | undefined)?.op;
      if (command === "daemon_call" && op) {
        this.ops.push(op);
        return (await this.answer(op)) as never;
      }
      return super.request(command);
    }
    inbox(): Op[] {
      return this.ops.filter((o) => o.op === "task_inbox");
    }
  }

  async function started(answer: (op: Op) => unknown) {
    seq = 0;
    const t = new Scripted(answer);
    const store = new DaemonStore();
    await store.start(t);
    t.sink?.({ kind: "tammad.events", reset: true, highWater: "0", events: [] });
    store.flushNow();
    return { t, store };
  }
  function send(t: FakeTransport, store: DaemonStore, events: unknown[]) {
    t.sink?.({ kind: "tammad.events", reset: false, highWater: String(seq), events: events as never });
    store.flushNow();
  }
  const card = (store: DaemonStore, id: string) => store.state.decisions.find((d) => d.id === id);

  it("loads them from the card's workflow inbox when the card arrives mid-session, npm run test first", async () => {
    const { t, store } = await started(() => ({ tasks: [task("task-tc1", "roombook")], pending_count: 1 }));
    send(t, store, [published("task-tc1", "roombook")]);
    expect(card(store, "task-tc1")?.testCommandCandidates).toBeUndefined();
    await vi.waitFor(() => expect(card(store, "task-tc1")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]));
    expect(t.inbox()).toEqual([{ op: "task_inbox", state: "pending", workflow_id: "test-command:roombook", limit: 200 }]);
    store.stop();
  });

  it("asks nothing for a replayed card that was already answered in the same batch", async () => {
    const { t, store } = await started(() => ({ tasks: [], pending_count: 0 }));
    send(t, store, [published("task-old", "roombook"), locked("task-old")]);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(card(store, "task-old")?.status).toBe("decided");
    expect(t.inbox()).toHaveLength(0);
    store.stop();
  });

  it("reads once per workflow for several cards in a batch, and joins reads already running", async () => {
    const { t, store } = await started((op) => ({
      tasks: op.workflow_id === "test-command:a" ? [task("task-a", "a")] : [task("task-b", "b")],
      pending_count: 1,
    }));
    send(t, store, [published("task-a", "a"), published("task-b", "b"), published("task-a", "a")]);
    await vi.waitFor(() => expect(card(store, "task-b")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]));
    expect(t.inbox().map((o) => o.workflow_id).sort()).toEqual(["test-command:a", "test-command:b"]);

    // Three calls while one read runs: that read, then one more.
    const before = t.inbox().length;
    await Promise.all([store.refreshTasks({ state: "pending" }), store.refreshTasks({ state: "pending" }), store.refreshTasks({ state: "pending" })]);
    expect(t.inbox().length - before).toBe(2);
    store.stop();
  });

  it("takes an empty list as none found, replacing commands loaded before", async () => {
    let candidates: unknown[] = ROOMBOOK;
    const { store } = await started(() => ({ tasks: [task("task-tc1", "roombook", { subject: { kind: "test_command", candidates } })], pending_count: 1 }));
    await store.refreshTasks({ state: "pending" });
    expect(card(store, "task-tc1")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]);
    candidates = [];
    await store.refreshTasks({ state: "pending" });
    expect(card(store, "task-tc1")?.testCommandCandidates).toEqual([]);
    store.stop();
  });

  it("loads the lint command found and sends the one the person confirms with the test command", async () => {
    const lintFound = { kind: "test_command", candidates: ROOMBOOK, lint_candidates: [["npm", "run", "lint"]] };
    const { t, store } = await started((op) =>
      op.op === "task_respond"
        ? { task: task("task-tc1", "roombook", { state: "resolved", revision: 2, subject: { kind: "test_command" }, response: { decision: "accept" } }) }
        : { tasks: [task("task-tc1", "roombook", { subject: lintFound })], pending_count: 1 },
    );
    await store.refreshTasks({ state: "pending" });
    expect(card(store, "task-tc1")?.lintCommandCandidates).toEqual(["npm run lint"]);
    await store.answerDecision("task-tc1", "accept", { notes: "npm run test", lintCommand: "npm run lint" });
    expect(t.ops.find((o) => o.op === "task_respond")).toMatchObject({ response: "accept", feedback: "npm run test", lint_command: "npm run lint" });
    store.stop();
  });

  it("loads a lint-only card and sends a cleared lint command as a decline of it", async () => {
    const lintOnly = { kind: "test_command", lint_only: true, candidates: [], lint_candidates: [["npm", "run", "lint"]] };
    const { t, store } = await started((op) =>
      op.op === "task_respond"
        ? { task: task("task-tc1", "roombook", { state: "resolved", revision: 2, subject: { kind: "test_command", lint_only: true }, response: { decision: "accept" } }) }
        : { tasks: [task("task-tc1", "roombook", { subject: lintOnly })], pending_count: 1 },
    );
    await store.refreshTasks({ state: "pending" });
    expect(card(store, "task-tc1")?.lintOnly).toBe(true);
    await store.answerDecision("task-tc1", "accept", { notes: "npm run test", lintCommand: "  " });
    expect(t.ops.find((o) => o.op === "task_respond")).toMatchObject({ response: "accept", lint_command: "" });
    store.stop();
  });

  it("never brings an answered card back from a read that saw it waiting", async () => {
    let reads = 0;
    let release: ((v: unknown) => void) | null = null;
    const { store } = await started((op) => {
      if (op.op === "task_respond") {
        return { task: task("task-tc1", "roombook", { state: "resolved", revision: 2, subject: { kind: "test_command" }, response: { decision: "reject" } }) };
      }
      reads += 1;
      if (reads === 1) return { tasks: [task("task-tc1", "roombook")], pending_count: 1 };
      return new Promise((resolve) => (release = resolve));
    });
    await store.refreshTasks({ state: "pending" });
    const stale = store.refreshTasks({ state: "all" });
    await vi.waitFor(() => expect(release).not.toBeNull());
    await store.answerDecision("task-tc1", "reject");
    expect(card(store, "task-tc1")?.status).toBe("decided");
    release!({ tasks: [task("task-tc1", "roombook")], pending_count: 1 });
    await stale;
    expect(card(store, "task-tc1")?.status).toBe("decided");
    expect(card(store, "task-tc1")?.taskRevision).toBe(2);
    store.stop();
  });

  it("never brings a card back that a LOCKED event decided while the read ran", async () => {
    let release: ((v: unknown) => void) | null = null;
    const { t, store } = await started(() => new Promise((resolve) => (release = resolve)));
    send(t, store, [published("task-tc1", "roombook")]);
    await vi.waitFor(() => expect(release).not.toBeNull());
    send(t, store, [locked("task-tc1")]);
    expect(card(store, "task-tc1")?.status).toBe("decided");
    release!({ tasks: [task("task-tc1", "roombook")], pending_count: 1 });
    await vi.advanceTimersByTimeAsync(0);
    expect(card(store, "task-tc1")?.status).toBe("decided");
    store.stop();
  });

  it("drops a read that resolves after the store stopped", async () => {
    let release: ((v: unknown) => void) | null = null;
    const { t, store } = await started(() => new Promise((resolve) => (release = resolve)));
    send(t, store, [published("task-tc1", "roombook")]);
    await vi.waitFor(() => expect(release).not.toBeNull());
    store.stop();
    const before = store.state.decisions.map((d) => ({ ...d }));
    release!({ tasks: [task("task-tc1", "roombook")], pending_count: 1 });
    await vi.advanceTimersByTimeAsync(0);
    expect(store.state.decisions).toEqual(before);
  });

  it("keeps commands already loaded when a reply leaves the field out", async () => {
    let subject: Record<string, unknown> = { kind: "test_command", candidates: ROOMBOOK };
    const { store } = await started(() => ({ tasks: [task("task-tc1", "roombook", { subject })], pending_count: 1 }));
    await store.refreshTasks({ state: "pending" });
    subject = { kind: "test_command" };
    await store.refreshTasks({ state: "pending" });
    expect(card(store, "task-tc1")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]);
    store.stop();
  });

  it("loads again after a reconnect during a retry's wait, and the old wait does nothing", async () => {
    let failing = true;
    const answer = () => {
      if (failing) throw new Error("daemon busy");
      return { tasks: [task("task-tc1", "roombook")], pending_count: 1 };
    };
    const { t, store } = await started(answer);
    send(t, store, [published("task-tc1", "roombook")]);
    await vi.advanceTimersByTimeAsync(0);
    expect(t.inbox()).toHaveLength(1); // the first try failed; the retry waits

    store.stop();
    failing = false;
    const t2 = new Scripted(answer);
    await store.start(t2);
    seq = 0;
    t2.sink?.({ kind: "tammad.events", reset: true, highWater: "1", events: [published("task-tc1", "roombook")] as never });
    store.flushNow();
    await vi.waitFor(() => expect(card(store, "task-tc1")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]));
    await vi.advanceTimersByTimeAsync(10_000);
    expect(t.inbox()).toHaveLength(1);
    expect(t2.inbox()).toHaveLength(1);
    expect(card(store, "task-tc1")?.testCommandLoadFailed).toBeFalsy();
    store.stop();
  });

  it("asks nothing for a card still buffered when the store stops", async () => {
    const { t, store } = await started(() => {
      throw new Error("daemon busy");
    });
    t.sink?.({ kind: "tammad.events", reset: false, highWater: "1", events: [published("task-tc1", "roombook")] as never });
    store.stop(); // applies the buffered card
    expect(card(store, "task-tc1")).toBeDefined();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(t.inbox()).toHaveLength(0);
    expect(card(store, "task-tc1")?.testCommandLoadFailed).toBeFalsy();
  });

  it("does not read again for a session that stopped, and a new session never joins its read", async () => {
    let release: ((v: unknown) => void) | null = null;
    const { t, store } = await started(() => new Promise((resolve) => (release = resolve)));
    const old = store.refreshTasks({ state: "pending" });
    void store.refreshTasks({ state: "pending" }); // asks for one more read
    await vi.waitFor(() => expect(release).not.toBeNull());
    store.stop();

    const t2 = new Scripted(() => ({ tasks: [task("task-tc1", "roombook")], pending_count: 1 }));
    await store.start(t2);
    const fresh = await store.refreshTasks({ state: "pending" });
    expect(fresh.map((d) => d.id)).toEqual(["task-tc1"]);
    expect(t2.inbox()).toHaveLength(1);

    release!({ tasks: [], pending_count: 0 });
    expect(await old).toEqual([]);
    await vi.advanceTimersByTimeAsync(0);
    expect(t.inbox()).toHaveLength(1);
    store.stop();
  });

  it("retries a failed read twice, then lets the person try again", async () => {
    let failing = true;
    const { t, store } = await started(() => {
      if (failing) throw new Error("daemon busy");
      return { tasks: [task("task-tc1", "roombook")], pending_count: 1 };
    });
    send(t, store, [published("task-tc1", "roombook")]);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(t.inbox()).toHaveLength(3);
    expect(card(store, "task-tc1")?.testCommandLoadFailed).toBe(true);
    expect(card(store, "task-tc1")?.testCommandCandidates).toBeUndefined();

    failing = false;
    await store.loadTestCommandCandidates("test-command:roombook");
    expect(card(store, "task-tc1")?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]);
    expect(card(store, "task-tc1")?.testCommandLoadFailed).toBeFalsy();
    store.stop();
  });
});

