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
 * Native desktop builds NEVER silently fall back to fake demo projects when
 * `tammad` is offline: if the bundled daemon has not connected yet, the UI
 * stays cleanly in `source: "tammad"` with an honest disconnected badge and a
 * Reconnect action (and zero fabricated projects).
 */
export class NativeTransport implements Transport {
  readonly name = "native";
  private live = false;

  constructor(private readonly shell: TauriShell) {}

  get isLive(): boolean {
    return this.live;
  }

  async connect(): Promise<ConnectionInfo> {
    const status = await this.shell.request("daemon_status", {});
    if (status.connected && status.daemon) {
      this.live = true;
      return {
        source: "tammad",
        native: true,
        handshake: liveHandshake(status.daemon),
        daemonStatus: status,
        note: `Live — tammad ${status.daemon.version} · ${status.endpoint}`,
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
          message: status.reason ?? "tammad is not running",
          server: { protocol: { major: 1, minor: 0 }, contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor } },
        },
      },
      daemonStatus: status,
      note: status.reason ?? "tammad is offline",
    };
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    // The single listener must exist before the host starts forwarding.
    const offShell = await this.shell.subscribe(sink);
    if (this.live) {
      try {
        await this.shell.request("daemon_attach", {});
      } catch (e) {
        offShell();
        throw e;
      }
    }
    return offShell;
  }

  request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    return this.shell.request(command, args);
  }

  close(): void {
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
          message: "tammad requires the TammaDesktop native host",
          server: { protocol: { major: 1, minor: 0 }, contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor } },
        },
      },
      daemonStatus: null,
      note: "tammad is not connected",
    };
  }

  async subscribe(_sink: EventSink): Promise<Unsubscribe> {
    return () => {};
  }

  async request<K extends CommandName>(command: K, _args: CommandArgs<K>): Promise<CommandResult<K>> {
    throw new TransportError("DAEMON.NOT_CONNECTED", `'${command}' requires a live tammad connection`);
  }

  close(): void {}
}

export function selectTransport(): Transport {
  return isTauri() ? new NativeTransport(new TauriShell()) : new OfflineTransport();
}
