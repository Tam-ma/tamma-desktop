import { CONTRACTS_VERSION, MAX_IPC_FRAME_BYTES, type ServerHello } from "@tamma/document-contracts";
import { isTauri } from "@tauri-apps/api/core";
import { TauriShell } from "./tauri-transport";
import { TransportError, type ConnectionInfo, type EventSink, type Transport, type Unsubscribe } from "./transport";
import type { CommandArgs, CommandName, CommandResult, DaemonInfo } from "./types";

/** tammad wire features (`daemon.status`, …) → contract capability ids. */
const FEATURE_CAPS: Record<string, string> = {
  "daemon.status": "daemon.status",
  "daemon.shutdown": "daemon.shutdown",
  "events.replay": "event.replay",
  "events.subscribe": "event.subscribe",
  "command.submit": "command.submit",
};

/** Express the host-verified `daemon.hello` ack in the contracts' ServerHello shape. */
export function liveHandshake(info: DaemonInfo): ServerHello {
  const [major, minor] = info.protocol.split(".").map((n) => Number.parseInt(n, 10));
  return {
    outcome: "accepted",
    protocol: { major: major && major > 0 ? major : 1, minor: minor && minor >= 0 ? minor : 0 },
    contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor },
    encoding: "json",
    maxFrameBytes: MAX_IPC_FRAME_BYTES,
    capabilities: [...new Set(info.features.map((f) => FEATURE_CAPS[f]).filter((c): c is string => !!c))],
    daemon: { version: info.version.slice(0, 64) || "unknown", instanceId: /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/.test(info.storeId) ? info.storeId : "tammad" },
  };
}

/**
 * Native shell + daemon transport. Shell commands (quit, stop, open externally,
 * deep links, tray/menu events) and daemon RPCs always go to the Tauri host.
 *
 * A disconnected host exposes the reason and can reconnect in place.
 */
export class NativeTransport implements Transport {
  readonly name = "native";
  private live = false;
  private closeSeq = 0;

  constructor(private readonly shell: TauriShell) {}

  get isLive(): boolean {
    return this.live;
  }

  async connect(): Promise<ConnectionInfo> {
    const [status, shellInfo] = await Promise.all([
      this.shell.request("daemon_status", {}),
      this.shell.request("shell_info", {}).catch(() => null),
    ]);
    const experimental = Array.isArray(shellInfo?.experimental) ? shellInfo.experimental : [];
    const platform = typeof shellInfo?.platform === "string" ? shellInfo.platform : undefined;
    if (status.connected && status.daemon) {
      this.live = true;
      return {
        source: "tammad",
        native: true,
        handshake: liveHandshake(status.daemon),
        daemonStatus: status,
        note: `Connected · Tamma ${status.daemon.version}`,
        experimental,
        ...(platform ? { platform } : {}),
      };
    }
    this.live = false;
    return {
      source: "tammad",
      native: true,
      handshake: {
        outcome: "rejected",
        error: {
          code: "IPC.HELLO.MALFORMED",
          message: status.reason ?? "Tamma isn't running",
          server: { protocol: { major: 1, minor: 0 }, contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor } },
        },
      },
      daemonStatus: status,
      note: status.reason ?? "Tamma is offline",
      experimental,
      ...(platform ? { platform } : {}),
    };
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    const closedBefore = this.closeSeq;
    const isClosed = () => this.closeSeq !== closedBefore || this.shell.subscribed === false;
    // The single listener must exist before the host starts forwarding.
    const offShell = await this.shell.subscribe(sink);
    if (isClosed()) {
      offShell();
      return () => {};
    }
    if (this.live) {
      try {
        await this.shell.request("daemon_attach", {});
      } catch (e) {
        offShell();
        throw e;
      }
      if (isClosed()) {
        offShell();
        return () => {};
      }
    }
    return offShell;
  }

  request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    return this.shell.request(command, args);
  }

  close(): void {
    this.closeSeq += 1;
    this.shell.close();
  }
}

/**
 * Honest offline transport used only when the frontend is opened outside the
 * native Tauri host (e.g. a plain browser tab during development). Never
 * fabricates projects, threads, or provider accounts.
 */
export class OfflineTransport implements Transport {
  readonly name = "offline";

  async connect(): Promise<ConnectionInfo> {
    return {
      source: "tammad",
      native: false,
      handshake: {
        outcome: "rejected",
        error: {
          code: "IPC.HELLO.MALFORMED",
          message: "This only works in the Tamma desktop app",
          server: { protocol: { major: 1, minor: 0 }, contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor } },
        },
      },
      daemonStatus: null,
      note: "Tamma isn't connected",
    };
  }

  async subscribe(_sink: EventSink): Promise<Unsubscribe> {
    return () => {};
  }

  async request<K extends CommandName>(command: K, _args: CommandArgs<K>): Promise<CommandResult<K>> {
    throw new TransportError("DAEMON.NOT_CONNECTED", `'${command}' needs Tamma to be connected`);
  }

  close(): void {}
}

export function selectTransport(): Transport {
  return isTauri() ? new NativeTransport(new TauriShell()) : new OfflineTransport();
}
