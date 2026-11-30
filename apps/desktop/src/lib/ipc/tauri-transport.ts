/**
 * Native host transport. This module is the ONLY place in the app that may
 * call Tauri's `listen()` — enforced by `anti-leak.test.ts`. The daemon store
 * subscribes once at app level; components never listen directly.
 */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { EventSink, Unsubscribe } from "./transport";
import { toTransportError } from "./transport";
import type { CommandArgs, CommandName, CommandResult, DaemonEvent } from "./types";

/** Must match `ipc::EVENT_CHANNEL` in src-tauri/src/ipc.rs. */
export const EVENT_CHANNEL = "tammad:events";

export class TauriShell {
  readonly name = "tauri";
  private unlisten: Unsubscribe | null = null;

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    if (this.unlisten) throw new Error("TauriShell supports a single app-level subscription");
    // Consume a native menu click exactly once, including clicks that opened
    // this window while its event listener was still starting.
    const deliverUpdateRequest = async () => {
      if (await invoke<boolean>("take_update_request")) sink({ kind: "shell.menu", action: "check_updates" });
    };
    const un = await listen<DaemonEvent>(EVENT_CHANNEL, (e) => {
      if (e.payload.kind === "shell.menu" && e.payload.action === "check_updates") void deliverUpdateRequest();
      else sink(e.payload);
    });
    await deliverUpdateRequest();
    this.unlisten = () => {
      un();
      this.unlisten = null;
    };
    return this.unlisten;
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    try {
      return await invoke<CommandResult<K>>(command, args);
    } catch (e) {
      throw toTransportError(e);
    }
  }

  close(): void {
    this.unlisten?.();
  }
}
