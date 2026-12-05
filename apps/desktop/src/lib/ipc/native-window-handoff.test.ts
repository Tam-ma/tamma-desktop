import { beforeEach, expect, it, vi } from "vitest";
import { TauriShell } from "./tauri-transport";
import { NativeTransport } from "./select";
import type { DaemonEvent } from "./types";

const host = vi.hoisted(() => ({
  listen: vi.fn<(name: string, cb: (event: { payload: DaemonEvent }) => void) => Promise<() => void>>(),
  invoke: vi.fn<(command: string) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: host.listen }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: host.invoke, isTauri: () => true }));

const callbacks = new Set<(event: { payload: DaemonEvent }) => void>();
const update = { kind: "shell.menu", action: "check_updates" } as const;
function deliver(payload: DaemonEvent) { for (const callback of callbacks) callback({ payload }); }

beforeEach(() => {
  callbacks.clear();
  host.invoke.mockReset().mockResolvedValue(false);
  host.listen.mockReset().mockImplementation(async (_name, cb) => {
    callbacks.add(cb);
    return () => { callbacks.delete(cb); };
  });
});

it("delivers a late update request to a replacement shell even if the retiring caller disposes twice", async () => {
  let resolve!: (clicked: boolean) => void;
  const reading = new Promise<boolean>(yes => { resolve = yes; });
  host.invoke.mockReturnValueOnce(reading);
  const old = new TauriShell();
  const retiring: DaemonEvent[] = [];
  const opening = old.subscribe(event => retiring.push(event));
  await Promise.resolve();
  expect(old.subscribed).toBe(true);
  old.close();
  const fresh = new TauriShell();
  const events: DaemonEvent[] = [];
  const stop = await fresh.subscribe(event => events.push(event));
  resolve(true);
  const disposeOld = await opening;
  disposeOld();
  disposeOld();
  deliver({ kind: "shell.menu", action: "settings" });
  expect(retiring).toEqual([]);
  expect(events).toEqual([update, { kind: "shell.menu", action: "settings" }]);
  expect(fresh.subscribed).toBe(true);
  stop();
  expect(fresh.subscribed).toBe(false);
});

it("keeps ordinary menu actions working after a pending-update read fails", async () => {
  const shell = new TauriShell();
  const events: DaemonEvent[] = [];
  const stop = await shell.subscribe(event => events.push(event));
  host.invoke.mockRejectedValueOnce(new Error("Native queue unavailable"));
  deliver(update);
  await Promise.resolve();
  deliver({ kind: "shell.menu", action: "settings" });
  expect(events).toEqual([{ kind: "shell.menu", action: "settings" }]);
  expect(shell.subscribed).toBe(true);
  stop();
});

it("disposes a listener registered after the transport closed without forwarding its actions", async () => {
  let register!: () => void;
  host.listen.mockImplementationOnce((_name, cb) => new Promise(resolve => {
    register = () => { callbacks.add(cb); resolve(() => { callbacks.delete(cb); }); };
  }));
  const shell = new TauriShell();
  const transport = new NativeTransport(shell);
  const events: DaemonEvent[] = [];
  const opening = transport.subscribe(event => events.push(event));
  transport.close();
  register();
  const stop = await opening;
  stop();
  deliver({ kind: "shell.menu", action: "settings" });
  expect(events).toEqual([]);
  expect(callbacks.size).toBe(0);
  expect(shell.subscribed).toBe(false);
});
