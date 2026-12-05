import { beforeEach, expect, it, vi } from "vitest";
import { EVENT_CHANNEL, TauriShell } from "./tauri-transport";
import type { DaemonEvent } from "./types";

const host = vi.hoisted(() => ({
  listeners: new Set<(e: { payload: DaemonEvent }) => void>(),
  pending: false,
  unavailable: false,
}));

vi.mock("@tauri-apps/api/event", () => ({
  async listen(channel: string, callback: (e: { payload: DaemonEvent }) => void) {
    if (channel !== EVENT_CHANNEL) throw new Error("unexpected channel");
    host.listeners.add(callback);
    return () => host.listeners.delete(callback);
  },
}));
vi.mock("@tauri-apps/api/core", () => ({
  async invoke(command: string) {
    if (command !== "take_update_request" || host.unavailable) throw new Error("host unavailable");
    const pending = host.pending;
    host.pending = false;
    return pending;
  },
}));

const update = { kind: "shell.menu", action: "check_updates" } as const;
function deliver(payload: DaemonEvent) {
  for (const listener of host.listeners) listener({ payload });
}

beforeEach(() => {
  host.listeners.clear();
  host.pending = false;
  host.unavailable = false;
});

it("delivers a queued update once and disconnects the event sink on close", async () => {
  host.pending = true;
  const events: DaemonEvent[] = [];
  const shell = new TauriShell();
  await shell.subscribe((event) => events.push(event));
  deliver(update);
  await Promise.resolve();
  expect(events).toEqual([update]);
  await expect(shell.subscribe(() => {})).rejects.toThrow(/single/);
  shell.close();
  deliver({ kind: "shell.menu", action: "settings" });
  expect(events).toEqual([update]);
});

// BUG: if fetching the pending menu action fails, the native listener is left attached.
it.fails("detaches a failed startup subscription before retrying", async () => {
  const events: DaemonEvent[] = [];
  const shell = new TauriShell();
  host.unavailable = true;
  await expect(shell.subscribe((event) => events.push(event))).rejects.toThrow("host unavailable");
  host.unavailable = false;
  await shell.subscribe((event) => events.push(event));
  deliver({ kind: "shell.menu", action: "settings" });
  expect(events).toHaveLength(1);
});

// BUG: subscribe only records ownership after both asynchronous startup operations finish.
it.fails("admits one app listener when startup calls overlap", async () => {
  const shell = new TauriShell();
  const results = await Promise.allSettled([shell.subscribe(() => {}), shell.subscribe(() => {})]);
  expect(results.filter((result) => result.status === "fulfilled")).toHaveLength(1);
});

// BUG: close during listener registration leaves the late subscription active.
it.fails("does not deliver menu actions after closing a shell during startup", async () => {
  const events: DaemonEvent[] = [];
  const shell = new TauriShell();
  const pending = shell.subscribe((event) => events.push(event));
  shell.close();
  await pending;
  deliver({ kind: "shell.menu", action: "settings" });
  expect(events).toEqual([]);
});

it("translates a native failure into a transport error with the original message", async () => {
  host.unavailable = true;
  await expect(new TauriShell().request("daemon_status", {})).rejects.toMatchObject({ message: "host unavailable" });
});
