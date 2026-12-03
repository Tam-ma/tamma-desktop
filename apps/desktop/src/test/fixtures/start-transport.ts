/**
 * A native-looking transport whose start outcome the test chooses, one per
 * `connect()`: a `START.*` failure the host reported, or a working connection.
 * Each connect can be held open (`gate`) so a test can see the progress state.
 */
import { CONTRACTS_VERSION } from "@tamma/document-contracts";
import { liveHandshake } from "../../lib/ipc/select";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "../../lib/ipc/transport";
import { TransportError } from "../../lib/ipc/transport";
import type { CommandArgs, CommandName, CommandResult, DaemonInfo } from "../../lib/ipc/types";

export type StartOutcome = { ok: true } | { ok: false; code: string; reason: string; folder?: string };

const DAEMON: DaemonInfo = {
  name: "tammad",
  version: "0.0.0-test",
  protocol: "1.0",
  storeId: "test-store",
  head: "0",
  endpointSource: "default",
  pid: null,
  features: [],
  userSessionVerified: true,
};

export class StartTransport implements Transport {
  readonly name = "start-test";
  connects = 0;
  /** When set, the next `connect()` waits for `release()`. */
  gate: Promise<void> | null = null;
  private open: (() => void) | null = null;

  constructor(private readonly outcomes: StartOutcome[]) {}

  hold(): void {
    this.gate = new Promise((resolve) => (this.open = resolve));
  }

  release(): void {
    this.open?.();
    this.gate = null;
    this.open = null;
  }

  async connect(): Promise<ConnectionInfo> {
    const outcome = this.outcomes[Math.min(this.connects, this.outcomes.length - 1)] ?? { ok: true };
    this.connects += 1;
    if (this.gate) await this.gate;
    if (outcome.ok) {
      return {
        source: "tammad",
        native: true,
        handshake: liveHandshake(DAEMON),
        daemonStatus: { connected: true, endpoint: "(test)", endpointPresent: true, reason: null, errorCode: null, lifecycle: "ready", daemon: DAEMON },
        note: "Connected",
      };
    }
    return {
      source: "tammad",
      native: true,
      handshake: {
        outcome: "rejected",
        error: {
          code: "IPC.HELLO.MALFORMED",
          message: outcome.reason,
          server: { protocol: { major: 1, minor: 0 }, contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor } },
        },
      },
      daemonStatus: { connected: false, endpoint: "(test)", endpointPresent: false, reason: outcome.reason, errorCode: outcome.code, errorFolder: outcome.folder ?? null, lifecycle: "detached", daemon: null },
      note: outcome.reason,
    };
  }

  async subscribe(_sink: EventSink): Promise<Unsubscribe> {
    return () => {};
  }

  async request<K extends CommandName>(command: K, _args: CommandArgs<K>): Promise<CommandResult<K>> {
    throw new TransportError("DAEMON.NOT_CONNECTED", `'${command}' is not available in this test`);
  }

  close(): void {}
}
