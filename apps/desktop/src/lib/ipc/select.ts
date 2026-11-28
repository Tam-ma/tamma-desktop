import { isTauri } from "@tauri-apps/api/core";
import { DemoTransport, type DemoOptions } from "./demo-transport";
import { TauriShell } from "./tauri-transport";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "./transport";
import { isShellCommand, type CommandArgs, type CommandName, type CommandResult } from "./types";

/**
 * Native shell + data source. Shell commands (quit, stop, open externally,
 * deep links, tray/menu events) always go to the Tauri host; daemon data comes
 * from `tammad` once the D1-1 client exists, and from the clearly labelled demo
 * daemon until then. Both feed ONE sink, so the store still has one subscription.
 */
export class NativeTransport implements Transport {
  readonly name = "native";

  constructor(
    private readonly shell: TauriShell,
    private readonly data: Transport,
  ) {}

  async connect(): Promise<ConnectionInfo> {
    const status = await this.shell.request("daemon_status", {});
    const info = await this.data.connect();
    return {
      ...info,
      native: true,
      daemonStatus: status,
      note: status.connected ? "Connected to tammad" : `Demo data — ${status.reason ?? "tammad unavailable"}`,
    };
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    const offShell = await this.shell.subscribe(sink);
    const offData = await this.data.subscribe(sink);
    return () => {
      offShell();
      offData();
    };
  }

  request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    return isShellCommand(command) ? this.shell.request(command, args) : this.data.request(command, args);
  }

  close(): void {
    this.shell.close();
    this.data.close();
  }
}

export function selectTransport(demo: DemoOptions = { autoplay: true }): Transport {
  const data = new DemoTransport(demo);
  return isTauri() ? new NativeTransport(new TauriShell(), data) : data;
}
