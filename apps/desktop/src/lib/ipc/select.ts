import { CONTRACTS_VERSION, MAX_IPC_FRAME_BYTES, type ServerHello } from "@tamma/document-contracts";
import { isTauri } from "@tauri-apps/api/core";
import { DemoTransport, type DemoOptions } from "./demo-transport";
import { TauriShell } from "./tauri-transport";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "./transport";
import { isShellCommand, type CommandArgs, type CommandName, type CommandResult, type DaemonInfo } from "./types";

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
 * Native shell + data source. Shell commands (quit, stop, open externally,
 * deep links, tray/menu events) always go to the Tauri host. Daemon data comes
 * from the live `tammad` the host attached to — or, ONLY when tammad is not
 * running, from the clearly labelled demo daemon. Either way the store holds
 * exactly one subscription: the host forwards tammad's stream onto the same
 * `tammad:events` channel as shell events.
 */
export class NativeTransport implements Transport {
  readonly name = "native";
  private live = false;
  private demo: Transport | null = null;

  constructor(
    private readonly shell: TauriShell,
    private readonly makeDemo: () => Transport,
  ) {}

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
    this.demo = this.makeDemo();
    const info = await this.demo.connect();
    return { ...info, native: true, daemonStatus: status, note: `Demo data — ${status.reason ?? "tammad unavailable"}` };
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
      return offShell;
    }
    const offData = this.demo ? await this.demo.subscribe(sink) : () => {};
    return () => {
      offShell();
      offData();
    };
  }

  request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    if (isShellCommand(command) || this.live || !this.demo) return this.shell.request(command, args);
    return this.demo.request(command, args);
  }

  close(): void {
    this.shell.close();
    this.demo?.close();
  }
}

export function selectTransport(demo: DemoOptions = { autoplay: true }): Transport {
  return isTauri() ? new NativeTransport(new TauriShell(), () => new DemoTransport(demo)) : new DemoTransport(demo);
}
