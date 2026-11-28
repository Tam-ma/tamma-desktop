import { describe, expect, it, vi } from "vitest";
import { DemoTransport } from "./demo-transport";
import { liveHandshake, NativeTransport } from "./select";
import type { TauriShell } from "./tauri-transport";
import type { DaemonInfo, DaemonStatus } from "./types";

const info: DaemonInfo = {
  name: "tammad",
  version: "0.1.0",
  protocol: "1.0",
  storeId: "store-1",
  head: "42",
  endpointSource: "pid_file",
  pid: 123,
  features: ["daemon.status", "events.subscribe", "command.submit", "bogus.feature"],
};

function fakeShell(status: Partial<DaemonStatus>) {
  const calls: string[] = [];
  const shell = {
    request: vi.fn(async (cmd: string) => {
      calls.push(cmd);
      if (cmd === "daemon_status") return { connected: false, endpoint: "/tmp/x/daemon.sock", reason: null, daemon: null, ...status };
      return { commandId: "c1", state: "committed" };
    }),
    subscribe: vi.fn(async () => {
      calls.push("subscribe");
      return () => calls.push("unsubscribe");
    }),
    close: vi.fn(),
  };
  return { shell: shell as unknown as TauriShell, calls };
}

describe("liveHandshake", () => {
  it("maps tammad features onto contract capabilities and drops unknown ones", () => {
    const h = liveHandshake(info);
    expect(h.outcome).toBe("accepted");
    if (h.outcome !== "accepted") return;
    expect(h.protocol).toEqual({ major: 1, minor: 0 });
    expect(h.capabilities.sort()).toEqual(["command.submit", "daemon.status", "event.subscribe"]);
    expect(h.daemon.instanceId).toBe("store-1");
  });
});

describe("NativeTransport", () => {
  it("goes live when the host attached to tammad: listener first, then daemon_attach", async () => {
    const { shell, calls } = fakeShell({ connected: true, daemon: info });
    const t = new NativeTransport(shell, () => new DemoTransport());
    const c = await t.connect();
    expect(c.source).toBe("tammad");
    expect(t.isLive).toBe(true);
    await t.subscribe(() => {});
    expect(calls).toEqual(["daemon_status", "subscribe", "daemon_attach"]);
    await t.request("lawh_vote", { decisionId: "d", optionId: "o" });
    expect(calls.at(-1)).toBe("lawh_vote");
  });

  it("falls back to clearly labelled demo data only when tammad is unavailable", async () => {
    const { shell, calls } = fakeShell({ connected: false, reason: "tammad is not running" });
    const t = new NativeTransport(shell, () => new DemoTransport({ autoplay: false }));
    const c = await t.connect();
    expect(c.source).toBe("demo");
    expect(c.native).toBe(true);
    expect(c.note).toBe("Demo data — tammad is not running");
    const off = await t.subscribe(() => {});
    expect(calls).not.toContain("daemon_attach");
    // Data commands go to the demo daemon; shell commands still hit the host.
    const r = await t.request("set_autonomy", { value: 80 });
    expect(r.state).toBe("committed");
    expect(calls).not.toContain("set_autonomy");
    await t.request("open_externally", { target: { kind: "url", url: "https://example.com" } });
    expect(calls).toContain("open_externally");
    off();
    t.close();
  });

  it("releases the shell listener if daemon_attach fails", async () => {
    const { shell, calls } = fakeShell({ connected: true, daemon: info });
    (shell.request as unknown as ReturnType<typeof vi.fn>).mockImplementation(async (cmd: string) => {
      calls.push(cmd);
      if (cmd === "daemon_status") return { connected: true, endpoint: "e", reason: null, daemon: info };
      throw new Error("attach failed");
    });
    const t = new NativeTransport(shell, () => new DemoTransport());
    await t.connect();
    await expect(t.subscribe(() => {})).rejects.toThrow("attach failed");
    expect(calls).toContain("unsubscribe");
  });
});
