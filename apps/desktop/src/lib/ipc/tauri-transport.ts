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

const UPDATE_REQUEST_EVENT: DaemonEvent = { kind: "shell.menu", action: "check_updates" };

// Process-wide handoff for a single-shot native `take_update_request` that resolves `true`
// after its subscribing shell closed (e.g. during `daemon.reconnect(selectTransport())`),
// so the user's Check for Updates click is never lost across reconnect.
let deferredUpdateRequest = false;
let activeAppSink: EventSink | null = null;

export class TauriShell {
  readonly name = "tauri";
  private unlisten: Unsubscribe | null = null;
  private activeToken: symbol | null = null;
  private sink: EventSink | null = null;

  get subscribed(): boolean {
    return this.unlisten !== null;
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    if (this.activeToken !== null) {
      throw new Error("TauriShell supports a single app-level subscription");
    }
    const token = Symbol("tauri-subscription");
    this.activeToken = token;
    let un: Unsubscribe | null = null;
    const isActive = () => this.activeToken === token;

    const detach: Unsubscribe = () => {
      if (un) {
        const fn = un;
        un = null;
        fn();
      }
      if (this.activeToken === token) {
        this.activeToken = null;
        this.unlisten = null;
        if (activeAppSink === this.sink) activeAppSink = null;
        this.sink = null;
      }
    };

    // Consume a native menu click exactly once, including clicks that opened
    // this window while its event listener was still starting.
    const deliverUpdateRequest = async () => {
      if (!isActive()) return;
      const hadDeferred = deferredUpdateRequest;
      deferredUpdateRequest = false;
      try {
        const pending = (await invoke<boolean>("take_update_request")) || hadDeferred;
        if (!pending) return;
        if (isActive()) {
          sink(UPDATE_REQUEST_EVENT);
        } else if (activeAppSink) {
          activeAppSink(UPDATE_REQUEST_EVENT);
        } else {
          deferredUpdateRequest = true;
        }
      } catch (err) {
        if (hadDeferred) deferredUpdateRequest = true;
        throw err;
      }
    };

    try {
      un = await listen<DaemonEvent>(EVENT_CHANNEL, (e) => {
        if (!isActive()) return;
        if (e.payload.kind === "shell.menu" && e.payload.action === "check_updates") {
          void deliverUpdateRequest().catch(() => {});
        } else {
          sink(e.payload);
        }
      });
      if (!isActive()) {
        detach();
        return () => {};
      }
      this.unlisten = detach;
      this.sink = sink;
      activeAppSink = sink;
      await deliverUpdateRequest();
      if (!isActive()) {
        detach();
        return () => {};
      }
      return detach;
    } catch (err) {
      detach();
      throw err;
    }
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    try {
      return await invoke<CommandResult<K>>(command, args);
    } catch (e) {
      throw toTransportError(e);
    }
  }

  close(): void {
    this.activeToken = null;
    const fn = this.unlisten;
    this.unlisten = null;
    if (activeAppSink === this.sink) activeAppSink = null;
    this.sink = null;
    fn?.();
  }
}
