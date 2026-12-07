import { expect, it, vi } from "vitest";
import { TauriShell } from "./tauri-transport";
import { NativeTransport } from "./select";

it("releases only the retiring subscription when the host finishes attaching after close", async () => {
  const shell = new TauriShell();
  const listeners = new Set<unknown>();
  vi.spyOn(shell, "subscribe").mockImplementation(async cb => {
    listeners.add(cb);
    return () => { listeners.delete(cb); };
  });
  vi.spyOn(shell, "subscribed", "get").mockImplementation(() => listeners.size > 0);
  vi.spyOn(shell, "close").mockImplementation(() => { listeners.clear(); });
  let finish!: () => void;
  vi.spyOn(shell, "request").mockImplementation(async cmd => {
    if (cmd === "daemon_status") return { connected: true, reason: null, endpoint: "/fixtures/socket",
      daemon: { name: "tammad", version: "1", protocol: "1.0", storeId: "fixture", head: "1", endpointSource: "pid_file", pid: 1, features: [] } };
    if (cmd === "daemon_attach") await new Promise<void>(resolve => { finish = resolve; });
    return {};
  });
  const transport = new NativeTransport(shell);
  await transport.connect();
  const opening = transport.subscribe(() => {});
  await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
  transport.close();
  const replacement = vi.fn();
  const stopFresh = await shell.subscribe(replacement);
  finish();
  const stopOld = await opening;
  stopOld();
  expect(listeners.has(replacement)).toBe(true);
  expect(listeners.size).toBe(1);
  stopFresh();
  expect(listeners.size).toBe(0);
});
