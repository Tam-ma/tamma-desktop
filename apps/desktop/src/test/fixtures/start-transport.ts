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

/** `throws`: `connect()` itself fails, before the host could say it is native. */
export type StartOutcome = { ok: true } | { ok: false; code: string; reason: string; folder?: string; throws?: boolean };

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
  /** Subscriptions taken, undone and closes, for the start-race checks. */
  subscribes = 0;
  unsubscribes = 0;
  closes = 0;
  /** When set, `subscribe()` waits for `releaseSubscribe()`. */
  subscribeGate: Promise<void> | null = null;
  private openSubscribe: (() => void) | null = null;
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

  holdSubscribe(): void {
    this.subscribeGate = new Promise((resolve) => (this.openSubscribe = resolve));
  }

  releaseSubscribe(): void {
    this.openSubscribe?.();
    this.subscribeGate = null;
    this.openSubscribe = null;
  }

  /** Subscriptions still in force. */
  get liveSubscriptions(): number {
    return this.subscribes - this.unsubscribes;
  }

  async connect(): Promise<ConnectionInfo> {
    const outcome = this.outcomes[Math.min(this.connects, this.outcomes.length - 1)] ?? { ok: true };
    this.connects += 1;
    if (this.gate) await this.gate;
    if (!outcome.ok && outcome.throws) throw new TransportError(outcome.code, outcome.reason);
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

  /** The last subscriber, for pushing host events in a test. */
  sink: EventSink | null = null;

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    if (this.subscribeGate) await this.subscribeGate;
    this.subscribes += 1;
    this.sink = sink;
    let done = false;
    return () => {
      if (done) return;
      done = true;
      this.unsubscribes += 1;
    };
  }

  async request<K extends CommandName>(command: K, _args: CommandArgs<K>): Promise<CommandResult<K>> {
    throw new TransportError("DAEMON.NOT_CONNECTED", `'${command}' is not available in this test`);
  }

  close(): void {
    this.closes += 1;
  }
}
