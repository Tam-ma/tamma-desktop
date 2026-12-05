import { expect, it, vi } from "vitest";
import { StartTransport } from "../../test/fixtures/start-transport";
import { DaemonStore } from "./daemon.svelte";

it("retains projected escalation, peer and Reading Room rows while their detail reads are unavailable", async () => {
  const transport = new StartTransport([{ ok: true }]);
  const store = new DaemonStore();
  await store.start(transport);
  const reads = new Set<string>();
  vi.spyOn(transport, "request").mockImplementation(async (_cmd, args) => {
    if ("op" in args) reads.add(args.op.op);
    throw new Error("Details temporarily unavailable");
  });
  try {
    const published = { decisionId: "task-escalate", projectId: "docs", workflowId: "release", title: "Check review", taskKind: "escalation" };
    const events = [
      { type: "LAWH.DECISION.PUBLISHED", payload: published },
      { type: "READING_ROOM.DECISION.REVISED", payload: { decisionId: published.decisionId, revision: 4, status: "open" } },
      { type: "ORC.PEER.RECEIVED", payload: { projectId: "docs", messageId: "question", fromProjectId: "review" } },
    ].map((event, i) => ({ ...event, seq: String(i + 1), event_id: "event-" + i, schema_version: 1,
      recorded_at: "2026-01-01T00:00:00Z", tags: [], correlation_id: "release" }));
    transport.sink?.({ kind: "tammad.events", highWater: "3", reset: false, events });
    store.flushNow();
    await vi.waitFor(() => expect(reads).toEqual(new Set(["task_inbox", "lawh_decisions", "orc_peer_messages"])));
    expect(store.pendingDecisions).toMatchObject([{ id: published.decisionId, revision: 4, title: published.title }]);
    expect(store.state.threads["docs"]).toContainEqual(expect.objectContaining({
      messageId: "question", direction: "inbound", fromProjectId: "review", toProjectId: "docs", text: null, status: "acked",
    }));
    expect(store.isLive).toBe(true);
  } finally { store.stop(); }
});

it("preserves confirmed remote settings and the last route if the follow-up status read fails", async () => {
  const store = new DaemonStore();
  vi.spyOn(store, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected command");
    if (args.op.op === "remote_status") throw new Error("Status unavailable");
    if (args.op.op === "remote_config_set") return { lan: { enabled: args.op.lan_enabled }, relay: { enabled: args.op.relay_enabled } };
    throw new Error("Unexpected read");
  });
  expect(await store.setRemoteSetting("remote.relay.enabled", true)).toMatchObject({ relay: { enabled: true } });
  expect(store.state.remoteSettings.relayEnabled).toBe(true);
  expect(store.state.remoteStatus).toBeNull();
});

it("opens a registered project and preserves its earlier result when its new repository check fails", async () => {
  const transport = new StartTransport([{ ok: true }]);
  const store = new DaemonStore();
  await store.start(transport);
  try {
    store.state.projects = [{ id: "docs", name: "Docs", registered: true, scratch: false, completed: false, status: "idle",
      currentTask: "", branch: null, pr: null, activeSubThreads: 0, pendingDecisions: 0 }];
    const failed: string[] = [];
    vi.spyOn(store, "call").mockImplementation(async op => {
      if (op.op === "repo_hygiene_status") return { project_id: "docs", outcome: "fixed", state: "done", rules_added: 2 };
      if (op.op === "repo_hygiene_run") { failed.push(op.project_id); throw new Error("Repository unavailable"); }
      return {};
    });
    await store.loadRepoHygiene("docs");
    store.selectProject("docs");
    await vi.waitFor(() => expect(failed).toEqual(["docs"]));
    expect(store.activeProject?.id).toBe("docs");
    expect(store.state.repoHygiene["docs"]).toMatchObject({ outcome: "fixed", rulesAdded: 2 });
  } finally { store.stop(); }
});
