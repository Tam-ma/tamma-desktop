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

  it("loads a test command card's commands when the card arrives mid-session", async () => {
    // The card's event leaves the commands out (they stay on this computer); the daemon's
    // inbox has them, as found in a roombook-shaped project (start, test and lint scripts).
    const card = {
      task_id: "task-tc1",
      kind: "test_command",
      state: "pending",
      revision: 1,
      project_id: "roombook",
      workflow_id: "test-command:roombook",
      title: "Which command checks work in this project?",
      summary: "Tamma checks its work by running this project's tests. Confirm the command it found, edit it, or decline: runs then end not done.",
      created_at: "2026-12-03T22:11:58.914Z",
      subject: { kind: "test_command", candidates: [["npm", "run", "test"], ["npm", "run", "lint"]] },
    };
    const inboxCalls: unknown[] = [];
    const t = new (class extends FakeTransport {
      override async request(command: CommandName, args?: unknown): Promise<never> {
        const op = (args as { op?: { op?: string } } | undefined)?.op;
        if (command === "daemon_call" && op?.op === "task_inbox") {
          inboxCalls.push(op);
          return { tasks: [card], pending_count: 1 } as never;
        }
        return super.request(command);
      }
    })();
    const store = new DaemonStore();
    await store.start(t);
    t.sink?.({ kind: "tammad.events", reset: true, highWater: "0", events: [] });
    store.flushNow();
    t.sink?.({
      kind: "tammad.events",
      reset: false,
      highWater: "1",
      events: [
        {
          seq: "1",
          event_id: "e-1",
          type: "LAWH.DECISION.PUBLISHED",
          schema_version: 1,
          recorded_at: "2026-12-03T22:11:58.914Z",
          correlation_id: "c-1",
          payload: {
            decisionId: card.task_id,
            projectId: card.project_id,
            title: card.title,
            summary: card.summary,
            source: "task",
            taskKind: "test_command",
            revision: 1,
            workflowId: card.workflow_id,
            subject: { kind: "test_command" },
            options: [{ id: "accept", label: "Confirm" }, { id: "reject", label: "Decline" }],
          },
          tags: [],
        },
      ],
    });
    store.flushNow();
    await vi.waitFor(() => expect(inboxCalls).toHaveLength(1));
    expect(inboxCalls[0]).toMatchObject({ op: "task_inbox", state: "pending" });
    await vi.waitFor(() =>
      expect(store.state.decisions.find((d) => d.id === card.task_id)?.testCommandCandidates).toEqual(["npm run test", "npm run lint"]),
    );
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
    expect(store.unreadAgentMessageCount("fresh-bg")).toBe(1);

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
    expect(store.unreadAgentMessageCount("fresh-bg")).toBe(2);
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
