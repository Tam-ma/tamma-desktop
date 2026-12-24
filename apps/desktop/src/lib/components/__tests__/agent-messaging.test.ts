import { render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultServerProfile } from "@tamma/document-contracts";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { ConnectionInfo, EventSink, Transport } from "../../ipc/transport";
import {
  DEFAULT_AGENT_MESSAGING_SETTINGS,
  normalizeThreadMessage,
  type AgentMessageSentItem,
  type AgentWaitItem,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type MessageItem,
  type Project,
  type StoredEvent,
  type ThreadMessage,
} from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, PROJECTED_TYPES } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import AgentMessageBubble from "../canvas/AgentMessageBubble.svelte";
import AgentMessageRow from "../canvas/AgentMessageRow.svelte";
import OrcRow from "../canvas/OrcRow.svelte";
import ProjectRow from "../nav/ProjectRow.svelte";
import AgentsMessagingSection from "../views/AgentsMessagingSection.svelte";
import { copy, copyRe } from "../../../test/copy";

/** Minimal local-fixture transport (no demo data). */
class LocalFixtureTransport implements Transport {
  readonly name = "local-fixture";
  sink: EventSink | null = null;
  calls: { command: CommandName; args: unknown }[] = [];
  resolvedAgentsMessaging: { enabled: boolean; cross_project: boolean } = {
    enabled: true,
    cross_project: false,
  };
  failSetLocal: string | null = null;

  async connect(): Promise<ConnectionInfo> {
    const p = defaultServerProfile({ capabilities: ["event.subscribe"] });
    return {
      source: "tammad",
      native: true,
      note: "local test fixture",
      daemonStatus: null,
      handshake: {
        outcome: "accepted",
        protocol: p.protocol,
        contracts: p.contracts,
        encoding: "json",
        maxFrameBytes: p.maxFrameBytes,
        capabilities: ["event.subscribe"],
        daemon: { version: "0.1.0-test", instanceId: "fixture" },
      },
    };
  }

  async subscribe(sink: EventSink) {
    this.sink = sink;
    return () => {
      this.sink = null;
    };
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    this.calls.push({ command, args });
    if (command === "daemon_call") {
      const op = (args as { op: DaemonOp }).op;
      if (op.op === "config_resolve") {
        return {
          digest: "sha256:fixture",
          generation: 1,
          valid: true,
          diagnostics: [],
          layers: ["builtin", "local"],
          value: { agents: { messaging: { ...this.resolvedAgentsMessaging } } },
        } as CommandResult<K>;
      }
      if (op.op === "config_set_local") {
        if (this.failSetLocal) throw new Error(this.failSetLocal);
        if (op.path === "agents.messaging.enabled" && typeof op.value === "boolean") {
          this.resolvedAgentsMessaging.enabled = op.value;
        }
        if (op.path === "agents.messaging.cross_project" && typeof op.value === "boolean") {
          this.resolvedAgentsMessaging.cross_project = op.value;
        }
        return { applied: true, scope: "local", generation: 2 } as CommandResult<K>;
      }
    }
    return { commandId: "cmd-fixture", state: "committed" } as CommandResult<K>;
  }

  close(): void {}
}

let seqCounter = 0;
function storedEvent(
  type: string,
  payload: Record<string, unknown>,
  tags: { key: string; value: string }[] = [],
): StoredEvent {
  seqCounter += 1;
  return {
    seq: String(seqCounter),
    event_id: `ev-${seqCounter}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T10:00:00Z",
    correlation_id: `corr-${seqCounter}`,
    payload,
    tags,
  };
}

function projectFixture(id: string, name: string): Project {
  return {
    id,
    name,
    scratch: false,
    branch: "feat/agent-thread-messaging",
    pr: null,
    status: "running",
    currentTask: "",
    activeSubThreads: 0,
    pendingDecisions: 0,
    completed: false,
  };
}

describe("normalizeThreadMessage", () => {
  it("normalizes snake_case daemon rows and defaults legacy rows to user / hop 0", () => {
    const agentMsg = normalizeThreadMessage({
      message_id: "m-1",
      thread_id: "th-receiver",
      body: "Please run clippy on crates/tamma-threads",
      created_at: "2026-11-30T10:01:00Z",
      sender_kind: "agent",
      sender_thread_id: "th-sender",
      sender_attempt_id: "att-9",
      sender_thread_title: "Rust daemon worker",
      hop: 2,
    });
    expect(agentMsg).toEqual({
      id: "m-1",
      threadId: "th-receiver",
      text: "Please run clippy on crates/tamma-threads",
      at: Date.parse("2026-11-30T10:01:00Z"),
      senderKind: "agent",
      senderThreadId: "th-sender",
      senderAttemptId: "att-9",
      senderThreadTitle: "Rust daemon worker",
      hop: 2,
    });

    const legacy = normalizeThreadMessage({
      id: "m-0",
      thread_id: "th-receiver",
      text: "User prompt",
      at: 1000,
    });
    expect(legacy?.senderKind).toBe("user");
    expect(legacy?.hop).toBe(0);
    expect(legacy?.senderThreadId).toBeNull();
  });
});

describe("AgentMessageBubble", () => {
  beforeEach(() => {
    Object.assign(daemon.state, initialDaemonState());
  });

  it("renders a distinct agent bubble with a clickable `From agent · <title>` chip", async () => {
    const opened: string[] = [];
    const msg: ThreadMessage = {
      id: "m-agent-1",
      threadId: "th-ui",
      text: "Daemon IPC methods are ready on feat/agent-thread-messaging.",
      at: Date.parse("2026-11-30T10:05:00Z"),
      senderKind: "agent",
      senderThreadId: "th-daemon",
      senderAttemptId: "att-1",
      senderThreadTitle: "Daemon builder",
      hop: 2,
    };

    render(AgentMessageBubble, {
      props: { message: msg, onOpenThread: (id: string) => opened.push(id) },
    });

    const bubble = screen.getByTestId("agent-message-bubble");
    expect(bubble).toHaveAttribute("data-sender-kind", "agent");
    expect(bubble).toHaveAttribute("data-sender-thread-id", "th-daemon");
    expect(bubble.className).toContain("bg-agent-msg-surface");
    expect(bubble.className).toContain("border-s-agent-msg");

    const chip = screen.getByRole("button", { name: /From agent · Daemon builder/ });
    expect(chip).toBeInTheDocument();
    expect(screen.getByTestId("agent-message-hop")).toHaveTextContent(copy("agentMessage.hop", { hop: 2 }));
    expect(screen.getByText(/Daemon IPC methods are ready/)).toBeInTheDocument();

    await userEvent.click(chip);
    expect(opened).toEqual(["th-daemon"]);
  });

  it("routes agent messages through OrcRow to AgentMessageBubble and keeps user messages distinct", () => {
    const agentItem: MessageItem = {
      kind: "message",
      id: "m-2",
      role: "user",
      author: "Planner",
      text: "Peer request from planner",
      at: 0,
      streaming: false,
      senderKind: "agent",
      senderThreadId: "th-planner",
      senderThreadTitle: "Planner thread",
      hop: 1,
    };
    const { unmount } = render(OrcRow, { props: { item: agentItem } });
    expect(screen.getByTestId("agent-message-bubble")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /From agent · Planner thread/ })).toBeInTheDocument();
    unmount();

    const userItem: MessageItem = {
      kind: "message",
      id: "m-3",
      role: "user",
      author: "you",
      text: "Normal user message",
      at: 0,
      streaming: false,
      senderKind: "user",
    };
    render(OrcRow, { props: { item: userItem } });
    expect(screen.queryByTestId("agent-message-bubble")).toBeNull();
    expect(screen.getByText("Normal user message")).toBeInTheDocument();
  });
});

describe("AgentMessageRow", () => {
  it("renders `Sent to <title> · queued|delivered right away` and links to the target thread", async () => {
    const opened: string[] = [];
    const sentQueued: AgentMessageSentItem = {
      kind: "agent_sent",
      id: "agent-sent-1",
      fromThreadId: "th-a",
      toThreadId: "th-b",
      toThreadTitle: "UI worker",
      messageId: "m-10",
      mode: "auto",
      outcome: "queued",
      at: 0,
    };
    const { unmount } = render(AgentMessageRow, {
      props: { item: sentQueued, onOpenThread: (id: string) => opened.push(id) },
    });

    const row = screen.getByTestId("agent-message-row");
    expect(row).toHaveTextContent(/Sent to\s+UI worker\s*·\s*queued/);
    await userEvent.click(screen.getByTestId("agent-target-link"));
    expect(opened).toEqual(["th-b"]);
    unmount();

    const sentSteered: AgentMessageSentItem = {
      ...sentQueued,
      id: "agent-sent-2",
      mode: "steer",
      outcome: "steered",
    };
    render(AgentMessageRow, { props: { item: sentSteered } });
    expect(screen.getByTestId("agent-message-row")).toHaveTextContent(/Sent to\s+UI worker\s*·\s*delivered right away/);
  });

  it("renders `Waiting on <title>…` while waiting and resolved status once finished", () => {
    const waitItem: AgentWaitItem = {
      kind: "agent_wait",
      id: "w-1",
      fromThreadId: "th-a",
      targetThreadId: "th-b",
      targetThreadTitle: "Reviewer",
      status: "waiting",
      at: 0,
    };
    const { unmount } = render(AgentMessageRow, { props: { item: waitItem } });
    expect(screen.getByTestId("agent-message-row")).toHaveTextContent(new RegExp(`${copy("agentMessage.waitingOn")}\\s+Reviewer…`));
    unmount();

    const timedOut: AgentWaitItem = { ...waitItem, status: "timed_out", timedOut: true, finishedAt: 5000 };
    render(AgentMessageRow, { props: { item: timedOut } });
    expect(screen.getByTestId("agent-wait-outcome")).toHaveTextContent(copy("agentMessage.timedOut"));
  });
});

describe("projection & unread agent-message dot", () => {
  beforeEach(() => {
    seqCounter = 0;
    Object.assign(daemon.state, initialDaemonState());
  });

  it("projects QUEUED, STEER, AGENT_MESSAGE.SENT, and AGENT_WAIT events into state", () => {
    expect(PROJECTED_TYPES).toContain("THREAD.AGENT_MESSAGE.SENT");
    expect(PROJECTED_TYPES).toContain("THREAD.AGENT_WAIT.STARTED");
    expect(PROJECTED_TYPES).toContain("THREAD.AGENT_WAIT.FINISHED");
    expect(PROJECTED_TYPES).toContain("THREAD.MESSAGE.QUEUED");
    expect(PROJECTED_TYPES).toContain("THREAD.STEER.APPLIED");

    const state = initialDaemonState();
    state.projects = [projectFixture("th-sender", "Sender"), projectFixture("th-target", "Target")];
    state.activeProjectId = "th-sender";
    const fx: Effect[] = [];

    applyStoredEvents(
      state,
      [
        storedEvent(
          "THREAD.AGENT_MESSAGE.SENT",
          {
            fromThreadId: "th-sender",
            toThreadId: "th-target",
            toThreadTitle: "Target",
            messageId: "msg-42",
            mode: "auto",
            outcome: "steered",
          },
          [
            { key: "threadId", value: "th-sender" },
            { key: "targetThreadId", value: "th-target" },
          ],
        ),
        storedEvent(
          "THREAD.STEER.APPLIED",
          {
            threadId: "th-target",
            steerId: "msg-42",
            text: "Please check contrast ratios",
            senderKind: "agent",
            senderThreadId: "th-sender",
            senderThreadTitle: "Sender",
            hop: 1,
          },
          [{ key: "threadId", value: "th-target" }],
        ),
        storedEvent(
          "THREAD.AGENT_WAIT.STARTED",
          { fromThreadId: "th-sender", targetThreadId: "th-target", waitId: "wait-1" },
          [
            { key: "threadId", value: "th-sender" },
            { key: "targetThreadId", value: "th-target" },
          ],
        ),
      ],
      false,
      fx,
    );

    const senderTimeline = state.threads["th-sender"] ?? [];
    expect(senderTimeline).toHaveLength(2);
    expect(senderTimeline[0]).toMatchObject({ kind: "agent_sent", toThreadId: "th-target", outcome: "steered" });
    expect(senderTimeline[1]).toMatchObject({ kind: "agent_wait", targetThreadId: "th-target", status: "waiting" });

    const targetTimeline = state.threads["th-target"] ?? [];
    expect(targetTimeline).toHaveLength(1);
    expect(targetTimeline[0]).toMatchObject({
      kind: "message",
      senderKind: "agent",
      senderThreadId: "th-sender",
      hop: 1,
      text: "Please check contrast ratios",
    });

    // Unread deduplicates msg-42 across SENT and STEER.APPLIED.
    expect(state.unreadAgentMessages["th-target"]).toEqual(["msg-42"]);

    applyStoredEvents(
      state,
      [
        storedEvent(
          "THREAD.AGENT_WAIT.FINISHED",
          { fromThreadId: "th-sender", targetThreadId: "th-target", waitId: "wait-1", timedOut: true },
          [{ key: "threadId", value: "th-sender" }],
        ),
      ],
      false,
      fx,
    );
    expect(senderTimeline[1]).toMatchObject({ kind: "agent_wait", status: "timed_out", timedOut: true });
  });

  it("shows an unread agent-message dot in ProjectRow and clears it when opened", async () => {
    const p1 = projectFixture("th-active", "Active thread");
    const p2 = projectFixture("th-other", "Other thread");
    daemon.state.projects = [p1, p2];
    daemon.state.activeProjectId = p1.id;
    daemon.state.unreadAgentMessages[p2.id] = ["m-99"];

    render(ProjectRow, { props: { project: p2 } });
    expect(screen.getByTestId("unread-agent-dot")).toBeInTheDocument();

    await userEvent.click(screen.getByText("Other thread"));
    expect(daemon.state.activeProjectId).toBe(p2.id);
    expect(daemon.hasUnreadAgentMessages(p2.id)).toBe(false);
    expect(screen.queryByTestId("unread-agent-dot")).toBeNull();
  });
});

describe("Settings → Agents (AgentsMessagingSection)", () => {
  let transport: LocalFixtureTransport;

  beforeEach(async () => {
    daemon.stop();
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.agentMessaging = { ...DEFAULT_AGENT_MESSAGING_SETTINGS };
    transport = new LocalFixtureTransport();
    await daemon.start(transport);
  });

  afterEach(() => {
    daemon.stop();
  });

  it("defaults to enabled=true, cross_project=false and persists toggles via config.set_local", async () => {
    render(AgentsMessagingSection);

    const enabledSwitch = screen.getByRole("switch", { name: copy("agents.messaging.enabled") });
    const crossSwitch = screen.getByRole("switch", { name: copy("agents.messaging.crossProject") });

    await waitFor(() => {
      expect(enabledSwitch).toHaveAttribute("aria-checked", "true");
      expect(crossSwitch).toHaveAttribute("aria-checked", "false");
    });

    await userEvent.click(enabledSwitch);
    await waitFor(() => expect(enabledSwitch).toHaveAttribute("aria-checked", "false"));

    await userEvent.click(crossSwitch);
    await waitFor(() => expect(crossSwitch).toHaveAttribute("aria-checked", "true"));

    const setLocalOps = transport.calls
      .filter((c) => c.command === "daemon_call")
      .map((c) => (c.args as { op: DaemonOp }).op)
      .filter((op) => op.op === "config_set_local");

    expect(setLocalOps).toEqual([
      { op: "config_set_local", path: "agents.messaging.enabled", value: false },
      { op: "config_set_local", path: "agents.messaging.cross_project", value: true },
    ]);
  });

  it("shows an error and keeps prior toggle value when config.set_local fails", async () => {
    transport.failSetLocal = "local catalog read-only";
    render(AgentsMessagingSection);

    const crossSwitch = screen.getByRole("switch", { name: copy("agents.messaging.crossProject") });
    await waitFor(() => expect(crossSwitch).toHaveAttribute("aria-checked", "false"));

    await userEvent.click(crossSwitch);
    await waitFor(() => expect(screen.getByTestId("agents-messaging-error")).toHaveTextContent("local catalog read-only"));
    expect(crossSwitch).toHaveAttribute("aria-checked", "false");
    vi.restoreAllMocks();
  });
});
