import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import type { ConnectionInfo, Transport } from "../../ipc/transport";
import type { CommandArgs, CommandName, CommandResult, DaemonInfo, LawhDecision } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyEvent, initialDaemonState } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";

const CLI_DAEMON: DaemonInfo = {
  name: "tammad",
  version: "0.1.14",
  protocol: "1.0",
  storeId: "store-cli",
  head: "1",
  endpointSource: "pid_file",
  pid: 4242,
  features: ["workflows", "providers"],
  userSessionVerified: false,
};

const DESKTOP_DAEMON: DaemonInfo = {
  ...CLI_DAEMON,
  pid: 5151,
  userSessionVerified: true,
};

function makeTransport(
  onRequest: <K extends CommandName>(command: K, args: CommandArgs<K>) => Promise<CommandResult<K>>,
  info: DaemonInfo = CLI_DAEMON,
): Transport {
  return {
    name: "native",
    async connect(): Promise<ConnectionInfo> {
      return {
        source: "tammad",
        native: true,
        handshake: {
          outcome: "accepted",
          protocol: { major: 1, minor: 0 },
          contracts: { major: 1, minor: 0 },
          encoding: "json",
          maxFrameBytes: 1024 * 1024,
          capabilities: ["daemon.status", "daemon.shutdown"],
          daemon: { version: info.version, instanceId: info.storeId },
        },
        daemonStatus: {
          connected: true,
          endpoint: "/tmp/tamma/daemon.sock",
          endpointPresent: true,
          reason: null,
          lifecycle: "ready",
          daemon: info,
        },
        note: `Connected · Tamma ${info.version}`,
        platform: "macos",
      };
    },
    async subscribe() {
      return () => {};
    },
    request: onRequest,
    close() {},
  };
}

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.chatProvider = null;
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

function makeGovernanceCard(): LawhDecision {
  return {
    id: "task-gov-1",
    projectId: "default",
    title: "The command line asks to change the automation level to 90",
    summary: "Allow or deny changing the automation level from 75 to 90.",
    url: "",
    status: "pending",
    severity: "always_escalate",
    source: "task",
    taskKind: "governance_change",
    taskRevision: 1,
    quorum: 1,
    at: Date.now(),
    myVote: null,
    lockedOption: null,
    options: [
      { id: "accept", label: "Allow", votes: 0, recommended: false },
      { id: "reject", label: "Deny", votes: 0, recommended: false },
    ],
  };
}

describe("CLI-bootstrapped daemon banner, restart flow, and governance card lock (N1)", () => {
  beforeEach(() => {
    localStorage.clear();
    resetStore();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("shows banner when attached to a CLI-started daemon, confirms active work, and clears banner after restart", async () => {
    const user = userEvent.setup();
    const restartCalls: boolean[] = [];
    const transport = makeTransport(async (command, args) => {
      if (command === "daemon_restart") {
        const confirmed = (args as { confirmed: boolean }).confirmed;
        restartCalls.push(confirmed);
        if (!confirmed) {
          return { outcome: "needs_confirm", activeCount: 2 } as CommandResult<typeof command>;
        }
        return { outcome: "restarted", daemon: DESKTOP_DAEMON } as CommandResult<typeof command>;
      }
      if (command === "daemon_call") {
        return { value: 75, min: 0, max: 100, policy_generation: 1, tasks: [], pending_count: 0 } as CommandResult<typeof command>;
      }
      throw new Error(`unexpected command: ${command}`);
    });

    render(App, { transport });

    const banner = await screen.findByTestId("cli-daemon-banner");
    expect(banner).toHaveTextContent(
      "Tamma was started from the command line, so settings can't be changed here. Restart Tamma to manage settings.",
    );

    // First click checks active work and asks confirmation when 2 tasks are active.
    await user.click(screen.getByTestId("restart-tamma-btn"));
    expect(restartCalls).toEqual([false]);
    expect(await screen.findByTestId("restart-tamma-warning")).toHaveTextContent("2 active tasks are running.");

    // Confirming stops the CLI-started daemon and relaunches with verified Desktop capability.
    await user.click(screen.getByTestId("restart-tamma-confirm"));
    expect(restartCalls).toEqual([false, true]);
    await waitFor(() => {
      expect(screen.queryByTestId("cli-daemon-banner")).toBeNull();
    });
    expect(daemon.needsDesktopRestart).toBe(false);
  });

  it("disables Allow/Deny on governance_change cards when attached to a CLI-started daemon and unlocks after restart", async () => {
    const user = userEvent.setup();
    const transport = makeTransport(async (command) => {
      if (command === "daemon_restart") {
        return { outcome: "restarted", daemon: DESKTOP_DAEMON } as CommandResult<typeof command>;
      }
      if (command === "daemon_call") {
        return { value: 75, min: 0, max: 100, policy_generation: 1, tasks: [], pending_count: 0 } as CommandResult<typeof command>;
      }
      throw new Error(`unexpected command: ${command}`);
    });
    await daemon.start(transport);

    const card = makeGovernanceCard();
    render(DecisionCard, { decision: card });

    const notice = screen.getByTestId("governance-restart-notice");
    expect(notice).toHaveTextContent(
      "Tamma was started from the command line, so settings can't be changed here. Restart Tamma to manage settings.",
    );
    expect(screen.getByTestId("decision-option-accept")).toBeDisabled();
    expect(screen.getByTestId("decision-option-reject")).toBeDisabled();

    // Restarting from the card unlocks the governance card.
    await user.click(screen.getByTestId("decision-restart-tamma"));
    await waitFor(() => {
      expect(screen.queryByTestId("governance-restart-notice")).toBeNull();
    });
    const checkbox = screen.getByRole("checkbox");
    expect(checkbox).not.toBeDisabled();
    await user.click(checkbox);
    expect(screen.getByTestId("decision-option-accept")).not.toBeDisabled();
    expect(screen.getByTestId("decision-option-reject")).not.toBeDisabled();
  });

  it("withdraws superseded governance_change cards on TASK.GATE.CANCELLED", () => {
    applyEvent(daemon.state, {
      kind: "tammad.events",
      reset: true,
      highWater: "2",
      events: [
        {
          seq: "1",
          event_id: "ev-gov-1",
          type: "LAWH.DECISION.PUBLISHED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:00Z",
          correlation_id: "c-1",
          tags: [],
          payload: {
            decisionId: "task-gov-old",
            projectId: "default",
            title: "The command line asks to change the automation level to 80",
            summary: "Old request",
            url: "",
            severity: "always_escalate",
            source: "task",
            taskKind: "governance_change",
            revision: 1,
            options: [
              { id: "accept", label: "Allow", votes: 0, recommended: false },
              { id: "reject", label: "Deny", votes: 0, recommended: false },
            ],
          },
        },
        {
          seq: "2",
          event_id: "ev-gov-cancel",
          type: "TASK.GATE.CANCELLED",
          schema_version: 1,
          recorded_at: "2026-11-30T10:00:01Z",
          correlation_id: "c-2",
          tags: [],
          payload: {
            task_id: "task-gov-old",
            status: "cancelled",
            workflow_id: "",
            reason: "superseded by newer automation level request",
          },
        },
      ],
    }, []);

    const d = daemon.state.decisions.find((x) => x.id === "task-gov-old");
    expect(d?.status).toBe("decided");
    expect(d?.lawhStatus).toBe("withdrawn");
    expect(daemon.pendingDecisions).toHaveLength(0);
  });
});
