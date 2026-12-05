import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EVENT_CHANNEL, TauriShell } from "../ipc/tauri-transport";
import { NativeTransport } from "../ipc/select";
import type { DaemonEvent, DaemonInfo } from "../ipc/types";
import type { DaemonOp } from "../ipc/daemon-ops";
import { encodeB64, obj, s } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";
import FailoverChain from "../components/usage/FailoverChain.svelte";
import ProjectsRootSetting from "../components/settings/ProjectsRootSetting.svelte";
import TerminalPane from "../components/dock/TerminalPane.svelte";
import { normalizeProviderInstance } from "../components/settings/providers/providerStatus";
import { ProviderSettingsStore, PROVIDERS_STORAGE_KEY } from "../components/settings/providers/providerStore.svelte";
import { ScrollbackRing } from "../terminal/session";
import { addProjectTargets, thisComputer } from "../shell/add-project-target.svelte";
import { latestChanges } from "../policy/dial";
import { initialDaemonState, recordPolicyChange } from "../stores/reducer";
import { extractRemoteTransportSettings } from "../devices/model";
import { DemoTransport } from "../../test/fixtures/demo-transport";

const host = vi.hoisted(() => ({
  listeners: new Set<(e: { payload: DaemonEvent }) => void>(),
  pending: false,
  unavailable: false,
  deferListen: null as null | (() => Promise<void>),
  deferInvoke: null as null | ((command: string) => Promise<void>),
  invokedCommands: [] as string[],
  daemonStatus: null as unknown,
}));

vi.mock("@tauri-apps/api/event", () => ({
  async listen(channel: string, callback: (e: { payload: DaemonEvent }) => void) {
    if (channel !== EVENT_CHANNEL) throw new Error("unexpected channel");
    if (host.deferListen) await host.deferListen();
    host.listeners.add(callback);
    return () => host.listeners.delete(callback);
  },
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  async invoke(command: string) {
    host.invokedCommands.push(command);
    if (command === "take_update_request") {
      if (host.unavailable) {
        if (host.deferInvoke) await host.deferInvoke(command);
        throw new Error("host unavailable");
      }
      // Rust atomically swaps check_requested -> false before returning the IPC reply.
      const pending = host.pending;
      host.pending = false;
      if (host.deferInvoke) await host.deferInvoke(command);
      return pending;
    }
    if (host.deferInvoke) await host.deferInvoke(command);
    if (host.unavailable) throw new Error("host unavailable");
    if (command === "daemon_status" && host.daemonStatus !== null) return host.daemonStatus;
    if (command === "shell_info") return { experimental: [], platform: "macos" };
    if (command === "daemon_attach") return { attached: true };
    throw new Error("host unavailable");
  },
}));

function deliverNative(payload: DaemonEvent) {
  for (const listener of host.listeners) listener({ payload });
}

beforeEach(() => {
  host.listeners.clear();
  host.pending = false;
  host.unavailable = false;
  host.deferListen = null;
  host.deferInvoke = null;
  host.invokedCommands = [];
  host.daemonStatus = null;
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.removeItem(PROVIDERS_STORAGE_KEY);
});

describe("TauriShell subscription lifecycle (items 1-3)", () => {
  it("detaches a failed startup subscription before retrying", async () => {
    const events: DaemonEvent[] = [];
    const shell = new TauriShell();
    host.unavailable = true;
    await expect(shell.subscribe((event) => events.push(event))).rejects.toThrow("host unavailable");
    expect(host.listeners.size).toBe(0);

    host.unavailable = false;
    await shell.subscribe((event) => events.push(event));
    deliverNative({ kind: "shell.menu", action: "settings" });
    expect(events).toHaveLength(1);
    shell.close();
  });

  it("admits one app listener when startup calls overlap", async () => {
    const shell = new TauriShell();
    const results = await Promise.allSettled([shell.subscribe(() => {}), shell.subscribe(() => {})]);
    expect(results.filter((result) => result.status === "fulfilled")).toHaveLength(1);
    expect(results.filter((result) => result.status === "rejected")).toHaveLength(1);
    expect(host.listeners.size).toBe(1);
    shell.close();
  });

  it("does not deliver menu actions after closing a shell during startup", async () => {
    const events: DaemonEvent[] = [];
    const shell = new TauriShell();
    const pending = shell.subscribe((event) => events.push(event));
    shell.close();
    await pending;
    expect(host.listeners.size).toBe(0);
    deliverNative({ kind: "shell.menu", action: "settings" });
    expect(events).toEqual([]);
  });

  it("preserves a pending update click when reconnect closes the old subscription mid-invoke", async () => {
    let releaseFirstInvoke!: () => void;
    let invokeCount = 0;
    host.pending = true;
    host.deferInvoke = (command) => {
      if (command !== "take_update_request") return Promise.resolve();
      invokeCount += 1;
      if (invokeCount === 1) {
        // Native side already swapped check_requested true -> false before awaiting reply.
        return new Promise<void>((resolve) => { releaseFirstInvoke = resolve; });
      }
      return Promise.resolve();
    };
    const oldEvents: DaemonEvent[] = [];
    const newEvents: DaemonEvent[] = [];
    const shell = new TauriShell();
    const first = shell.subscribe((event) => oldEvents.push(event));
    await Promise.resolve();
    await Promise.resolve();
    // Simulate reconnect: close old listener while its take_update_request reply is pending,
    // and subscribe a replacement listener while native check_requested is now false.
    expect(host.pending).toBe(false);
    shell.close();
    const second = shell.subscribe((event) => newEvents.push(event));
    await second;
    expect(newEvents).toEqual([]);
    releaseFirstInvoke();
    await first;
    expect(oldEvents).toEqual([]);
    expect(newEvents).toEqual([{ kind: "shell.menu", action: "check_updates" }]);
    shell.close();
  });

  it("hands off a consumed update click to a replacement TauriShell created on reconnect", async () => {
    let releaseFirstInvoke!: () => void;
    let firstCall = true;
    host.pending = true;
    host.deferInvoke = (command) => {
      if (command !== "take_update_request" || !firstCall) return Promise.resolve();
      firstCall = false;
      return new Promise<void>((resolve) => { releaseFirstInvoke = resolve; });
    };
    const oldEvents: DaemonEvent[] = [];
    const shell1 = new TauriShell();
    const pending = shell1.subscribe((event) => oldEvents.push(event));
    await Promise.resolve();
    await Promise.resolve();
    shell1.close();
    releaseFirstInvoke();
    await pending;
    expect(oldEvents).toEqual([]);

    // Reconnect instantiates a new TauriShell after the old invoke already cleared host.pending.
    const newEvents: DaemonEvent[] = [];
    const shell2 = new TauriShell();
    await shell2.subscribe((event) => newEvents.push(event));
    expect(newEvents).toEqual([{ kind: "shell.menu", action: "check_updates" }]);
    shell2.close();
  });

  it("delivers two update events when a deferred click and a fresh click both occur across reconnect", async () => {
    let releaseFirstInvoke!: () => void;
    let firstCall = true;
    host.pending = true;
    host.deferInvoke = (command) => {
      if (command !== "take_update_request" || !firstCall) return Promise.resolve();
      firstCall = false;
      return new Promise<void>((resolve) => { releaseFirstInvoke = resolve; });
    };
    const oldEvents: DaemonEvent[] = [];
    const shell1 = new TauriShell();
    const pending = shell1.subscribe((event) => oldEvents.push(event));
    await Promise.resolve();
    await Promise.resolve();
    shell1.close();
    releaseFirstInvoke();
    await pending;
    expect(oldEvents).toEqual([]);

    // A second Check for Updates click arrives natively before the replacement subscribes.
    host.pending = true;
    const newEvents: DaemonEvent[] = [];
    const shell2 = new TauriShell();
    await shell2.subscribe((event) => newEvents.push(event));
    expect(newEvents).toEqual([
      { kind: "shell.menu", action: "check_updates" },
      { kind: "shell.menu", action: "check_updates" },
    ]);
    shell2.close();
  });

  it("does not strand a deferred click when a superseded subscribe invoke rejects", async () => {
    // Seed 1 deferred click from a closed first shell.
    let releaseFirstInvoke!: () => void;
    let callNum = 0;
    host.pending = true;
    host.deferInvoke = (command) => {
      if (command !== "take_update_request") return Promise.resolve();
      callNum += 1;
      if (callNum === 1) {
        return new Promise<void>((resolve) => { releaseFirstInvoke = resolve; });
      }
      return Promise.resolve();
    };
    const shell1 = new TauriShell();
    const p1 = shell1.subscribe(() => {});
    await Promise.resolve();
    await Promise.resolve();
    shell1.close();
    releaseFirstInvoke();
    await p1;

    // Second shell's take_update_request rejects after it closes and shell3 has already subscribed.
    let rejectSecondInvoke!: (err: Error) => void;
    let callNum2 = 0;
    host.deferInvoke = (command) => {
      if (command !== "take_update_request") return Promise.resolve();
      callNum2 += 1;
      if (callNum2 === 1) {
        return new Promise<void>((_resolve, reject) => { rejectSecondInvoke = reject; });
      }
      return Promise.resolve();
    };
    const shell2 = new TauriShell();
    const p2 = shell2.subscribe(() => {});
    await Promise.resolve();
    await Promise.resolve();
    shell2.close();

    // Third shell subscribes and must immediately receive the deferred click rather than seeing it stranded.
    const events3: DaemonEvent[] = [];
    const shell3 = new TauriShell();
    await shell3.subscribe((event) => events3.push(event));
    expect(events3).toEqual([{ kind: "shell.menu", action: "check_updates" }]);

    // Old invoke rejecting later must not corrupt state or replay.
    rejectSecondInvoke(new Error("stale invoke failed"));
    await expect(p2).rejects.toThrow("stale invoke failed");
    shell3.close();

    const events4: DaemonEvent[] = [];
    const shell4 = new TauriShell();
    await shell4.subscribe((event) => events4.push(event));
    expect(events4).toEqual([]);
    shell4.close();
  });

  it("preserves undelivered fresh events without replaying already-delivered events when a sink throws", async () => {
    // Seed 2 deferred clicks across two closed shells.
    for (let s = 0; s < 2; s += 1) {
      let releaseInvoke!: () => void;
      let first = true;
      host.pending = true;
      host.deferInvoke = (command) => {
        if (command !== "take_update_request" || !first) return Promise.resolve();
        first = false;
        return new Promise<void>((resolve) => { releaseInvoke = resolve; });
      };
      const oldShell = new TauriShell();
      const pending = oldShell.subscribe(() => {});
      await Promise.resolve();
      await Promise.resolve();
      oldShell.close();
      releaseInvoke();
      await pending;
    }

    // A fresh click arrives too (total 3: 2 deferred + 1 fresh).
    // Callback #1 succeeds, callback #2 throws — only the 1 remaining undelivered click may be preserved.
    host.pending = true;
    host.deferInvoke = null;
    const delivered: DaemonEvent[] = [];
    let calls = 0;
    const shell2 = new TauriShell();
    await expect(shell2.subscribe((event) => {
      calls += 1;
      if (calls === 2) throw new Error("sink boom");
      delivered.push(event);
    })).rejects.toThrow("sink boom");
    expect(calls).toBe(2);
    expect(delivered).toHaveLength(1);

    // Next subscription receives ONLY the 1 remaining undelivered event (old code restored 2).
    const events3: DaemonEvent[] = [];
    const shell3 = new TauriShell();
    await shell3.subscribe((event) => events3.push(event));
    expect(events3).toEqual([{ kind: "shell.menu", action: "check_updates" }]);
    shell3.close();
  });

  it("does not consume take_update_request when closed before listen resolves", async () => {
    let releaseListen!: () => void;
    host.pending = true;
    host.deferListen = () => new Promise<void>((resolve) => { releaseListen = resolve; });
    const shell = new TauriShell();
    const pending = shell.subscribe(() => {});
    shell.close();
    releaseListen();
    await pending;
    expect(host.pending).toBe(true);
    expect(host.invokedCommands).not.toContain("take_update_request");
  });

  it("never calls daemon_attach when NativeTransport closes during listener registration", async () => {
    const liveDaemon: DaemonInfo = {
      name: "tammad",
      version: "0.1.40",
      protocol: "1.0",
      storeId: "store-1",
      head: "1",
      endpointSource: "pid_file",
      pid: 42,
      features: ["daemon.status", "events.subscribe"],
    };
    host.daemonStatus = { connected: true, endpoint: "/tmp/daemon.sock", reason: null, daemon: liveDaemon };
    const transport = new NativeTransport(new TauriShell());
    await transport.connect();
    expect(transport.isLive).toBe(true);

    let releaseListen!: () => void;
    host.deferListen = () => new Promise<void>((resolve) => { releaseListen = resolve; });
    const events: DaemonEvent[] = [];
    const pending = transport.subscribe((e) => events.push(e));
    transport.close();
    releaseListen();
    await pending;

    expect(host.listeners.size).toBe(0);
    expect(host.invokedCommands).not.toContain("daemon_attach");
    deliverNative({ kind: "shell.menu", action: "settings" });
    expect(events).toEqual([]);
  });
});

describe("FailoverChain stale response guard (item 5)", () => {
  function simulation(account: string) {
    return {
      selected: { instance_id: account, model: "fast" },
      decisions: [{ instance_id: account, position: 1, model: "fast", eligible: true }],
    };
  }

  it("keeps reviewer results when the initial coder simulation arrives last", async () => {
    let finishCoder!: (raw: unknown) => void;
    const pending = new Promise((resolve) => { finishCoder = resolve; });
    vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
      const op = (args as { op: DaemonOp }).op;
      if (op.op !== "routing_simulate") throw new Error("unexpected operation");
      return op.role === "coder" ? pending : Promise.resolve(simulation(op.role + "-account"));
    });
    render(FailoverChain, { props: { now: 0 } });
    await fireEvent.click(screen.getByRole("radio", { name: "reviewer" }));
    await screen.findByText("reviewer-account");
    finishCoder(simulation("coder-account"));
    await pending;
    await tick();
    expect(screen.getByRole("radio", { name: "reviewer" })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByTestId("chain-step")).toHaveTextContent("reviewer-account");
  });

  it("ignores a late error from an earlier role simulation", async () => {
    let failCoder!: (err: Error) => void;
    const pending = new Promise((_resolve, reject) => { failCoder = reject; });
    vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
      const op = (args as { op: DaemonOp }).op;
      if (op.op !== "routing_simulate") throw new Error("unexpected operation");
      return op.role === "coder" ? pending : Promise.resolve(simulation(op.role + "-account"));
    });
    render(FailoverChain, { props: { now: 0 } });
    await fireEvent.click(screen.getByRole("radio", { name: "reviewer" }));
    await screen.findByText("reviewer-account");
    failCoder(new Error("late coder error"));
    await pending.catch(() => {});
    await tick();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByTestId("chain-step")).toHaveTextContent("reviewer-account");
  });
});

describe("ProjectsRootSetting opening read race (item 6)", () => {
  const initial = { path: "/work/default", isDefault: true };
  const chosen = { path: "/work/chosen", isDefault: false };

  it("preserves the chosen folder when the initial read finishes late", async () => {
    let release!: (value: typeof initial) => void;
    const opening = new Promise<typeof initial>((resolve) => { release = resolve; });
    vi.spyOn(daemon, "request").mockImplementation((cmd) => (cmd === "projects_root_get" ? opening : Promise.resolve(chosen)));
    render(ProjectsRootSetting);
    await fireEvent.click(screen.getByTestId("projects-root-pick"));
    await screen.findByText(chosen.path);
    release(initial);
    await opening;
    await tick();
    expect(screen.getByTestId("projects-root-path")).toHaveTextContent(chosen.path);
  });

  it("preserves the chosen folder when the initial read rejects late", async () => {
    let rejectOpening!: (err: Error) => void;
    const opening = new Promise<typeof initial>((_resolve, reject) => { rejectOpening = reject; });
    vi.spyOn(daemon, "request").mockImplementation((cmd) => (cmd === "projects_root_get" ? opening : Promise.resolve(chosen)));
    render(ProjectsRootSetting);
    await fireEvent.click(screen.getByTestId("projects-root-pick"));
    await screen.findByText(chosen.path);
    rejectOpening(new Error("late failure"));
    await opening.catch(() => {});
    await tick();
    expect(screen.getByTestId("projects-root-path")).toHaveTextContent(chosen.path);
  });
});

describe("ProviderSettingsStore persistence (item 7)", () => {
  it("keeps the origin of a redirected normal folder when reopening settings offline", () => {
    const instance = normalizeProviderInstance({
      instance_id: "build",
      driver: "codex",
      profile_env: "CODEX_HOME",
      account_folder: "/profiles/build",
      account_folder_source: "XDG_CONFIG_HOME",
    })!;
    new ProviderSettingsStore(localStorage).replaceInstancesFromDaemon([instance]);
    expect(new ProviderSettingsStore(localStorage).instances[0]).toMatchObject({
      profileEnvVar: "CODEX_HOME",
      accountFolderSource: "XDG_CONFIG_HOME",
    });
  });
});

describe("ScrollbackRing byte caps and split ANSI escapes (items 8-10)", () => {
  it("bounds retained partial output before the first newline", () => {
    const ring = new ScrollbackRing(10, 16);
    ring.append("x".repeat(32));
    expect(ring.view().map((line) => line.text).join("").length).toBeLessThanOrEqual(16);
    expect(ring.byteSize).toBeLessThanOrEqual(16);
  });

  it("bounds multibyte partial output on valid UTF-8 code-point boundaries", () => {
    const ring = new ScrollbackRing(10, 5);
    ring.append("😀😀😀");
    expect(ring.view().map((line) => line.text)).toEqual(["😀"]);
    expect(ring.byteSize).toBe(4);
  });

  it("counts the encoded size of non-ASCII lines against the byte limit", () => {
    const ring = new ScrollbackRing(10, 8);
    ring.append("界界\n界\n");
    expect(ring.view().map((line) => line.text)).toEqual(["界"]);
    expect(ring.byteSize).toBe(4);
  });

  it("renders the same text when a terminal colour sequence spans two output pages", () => {
    const ring = new ScrollbackRing();
    ring.append("\x1b[3");
    ring.append("1mfailed\x1b[0m\n");
    expect(ring.view()[0]?.text).toBe("failed");
  });

  it("buffers split bare ESC and OSC sequences across output pages", () => {
    const ring = new ScrollbackRing();
    ring.append("ok\x1b");
    ring.append("[32m!\x1b]0;title\x1b");
    ring.append("\\done\n");
    expect(ring.view()[0]?.text).toBe("ok!done");
  });

  it("discards split OSC sequences longer than 4096 characters without leaking payload", () => {
    const ringBel = new ScrollbackRing();
    ringBel.append("\x1b]52;c;" + "A".repeat(5000));
    ringBel.append("B".repeat(500) + "\x07visible\n");
    expect(ringBel.view().map((l) => l.text)).toEqual(["visible"]);

    const ringSt = new ScrollbackRing();
    ringSt.append("before\x1b]0;" + "X".repeat(5000) + "\x1b");
    ringSt.append("\\after\n");
    expect(ringSt.view().map((l) => l.text)).toEqual(["beforeafter"]);
  });

  it("renders TerminalPane output cleanly when an ANSI colour sequence spans two pty_read pages", async () => {
    let readCount = 0;
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op: DaemonOp }).op;
      if (op.op === "pty_list") {
        return {
          terminals: [{
            terminal_id: "term-1",
            epoch: "ep-1",
            program: "zsh",
            cwd: "/workspace/repo",
            size: { rows: 24, cols: 80 },
            head: 20,
            retained_from: 0,
            lease_holder: null,
            lease_fence: null,
            exit: null,
          }],
        };
      }
      if (op.op === "pty_read") {
        readCount += 1;
        if (readCount === 1) {
          return { epoch: "ep-1", from: 0, next: 3, head: 16, retained_from: 0, data: encodeB64("\x1b[3"), more: true, reset: null };
        }
        if (readCount === 2) {
          return { epoch: "ep-1", from: 3, next: 16, head: 16, retained_from: 0, data: encodeB64("1mfailed\x1b[0m\n"), more: false, reset: null };
        }
        return { epoch: "ep-1", from: 16, next: 16, head: 16, retained_from: 0, data: "", more: false, reset: null };
      }
      throw new Error(`unexpected op: ${op.op}`);
    });
    render(TerminalPane);
    const out = await screen.findByTestId("terminal-output");
    await vi.waitFor(() => {
      expect(out.textContent).toContain("failed");
    });
    expect(out.textContent).not.toContain("[3");
    expect(out.textContent).not.toContain("[31m");
  });

  it("serializes TerminalPane pty_read polls so a delayed earlier read cannot expose an OSC payload after a newer poll", async () => {
    vi.useFakeTimers();
    try {
      let releaseFirstRead!: (raw: unknown) => void;
      let readCalls = 0;
      let inFlight = 0;
      let maxInFlight = 0;
      const seenCursors: unknown[] = [];
      const firstChunk = "\x1b]0;secret-osc-payload";
      const secondChunk = "\x07visible\n";

      vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
        const op = (args as { op: DaemonOp }).op;
        if (op.op === "pty_list") {
          return Promise.resolve({
            terminals: [{
              terminal_id: "term-1",
              epoch: "ep-1",
              program: "zsh",
              cwd: "/workspace/repo",
              size: { rows: 24, cols: 80 },
              head: firstChunk.length + secondChunk.length,
              retained_from: 0,
              lease_holder: null,
              lease_fence: null,
              exit: null,
            }],
          });
        }
        if (op.op === "pty_read") {
          readCalls += 1;
          inFlight += 1;
          maxInFlight = Math.max(maxInFlight, inFlight);
          seenCursors.push(op.cursor ?? null);
          if (readCalls === 1) {
            return new Promise((resolve) => {
              releaseFirstRead = (raw) => {
                inFlight -= 1;
                resolve(raw);
              };
            });
          }
          inFlight -= 1;
          if (readCalls === 2) {
            return Promise.resolve({
              epoch: "ep-1",
              from: firstChunk.length,
              next: firstChunk.length + secondChunk.length,
              head: firstChunk.length + secondChunk.length,
              retained_from: 0,
              data: encodeB64(secondChunk),
              more: false,
              reset: null,
            });
          }
          return Promise.resolve({
            epoch: "ep-1",
            from: firstChunk.length + secondChunk.length,
            next: firstChunk.length + secondChunk.length,
            head: firstChunk.length + secondChunk.length,
            retained_from: 0,
            data: "",
            more: false,
            reset: null,
          });
        }
        throw new Error(`unexpected op: ${op.op}`);
      });

      render(TerminalPane);
      await vi.advanceTimersByTimeAsync(0);
      await tick();
      expect(readCalls).toBe(1);

      // Interval fires while read #1 is still delayed: must queue rather than issue an overlapping read.
      await vi.advanceTimersByTimeAsync(600);
      expect(readCalls).toBe(1);
      expect(maxInFlight).toBe(1);

      releaseFirstRead({
        epoch: "ep-1",
        from: 0,
        next: firstChunk.length,
        head: firstChunk.length + secondChunk.length,
        retained_from: 0,
        data: encodeB64(firstChunk),
        more: false,
        reset: null,
      });
      await vi.advanceTimersByTimeAsync(0);
      await tick();

      const out = screen.getByTestId("terminal-output");
      expect(maxInFlight).toBe(1);
      expect(seenCursors.slice(0, 2)).toEqual([null, { epoch: "ep-1", offset: firstChunk.length }]);
      expect(out.textContent).toContain("visible");
      expect(out.textContent).not.toContain("secret-osc-payload");
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops reading an old tab, never acquires the newly selected tab's lease, and drops stale errors on delayed poll completion", async () => {
    vi.useFakeTimers();
    try {
      let releaseARead!: (raw: unknown) => void;
      let rejectARead!: (err: Error) => void;
      const readTerminalIds: string[] = [];
      const acquiredTerminalIds: string[] = [];
      const baseTime = 10_000;
      vi.setSystemTime(baseTime);

      vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
        const op = (args as { op: DaemonOp }).op;
        if (op.op === "pty_list") {
          return Promise.resolve({
            terminals: [
              {
                terminal_id: "term-a",
                epoch: "ep-a",
                program: "zsh",
                cwd: "/workspace/a",
                size: { rows: 24, cols: 80 },
                head: 10,
                retained_from: 0,
                lease_holder: acquiredTerminalIds.includes("term-a") ? 7 : null,
                lease_fence: acquiredTerminalIds.includes("term-a") ? 1 : null,
                exit: null,
              },
              {
                terminal_id: "term-b",
                epoch: "ep-b",
                program: "bash",
                cwd: "/workspace/b",
                size: { rows: 24, cols: 80 },
                head: 0,
                retained_from: 0,
                lease_holder: null,
                lease_fence: null,
                exit: null,
              },
            ],
          });
        }
        if (op.op === "pty_lease_acquire") {
          acquiredTerminalIds.push(op.terminal_id);
          return Promise.resolve({
            terminal_id: op.terminal_id,
            lease_id: `lease-${op.terminal_id}`,
            holder: 7,
            fence: 1,
            ttl_ms: 1_000,
            took_over: false,
          });
        }
        if (op.op === "pty_read") {
          readTerminalIds.push(op.terminal_id);
          const aCount = readTerminalIds.filter((t) => t === "term-a").length;
          if (op.terminal_id === "term-a" && aCount === 2) {
            return new Promise((resolve) => { releaseARead = resolve; });
          }
          if (op.terminal_id === "term-a" && aCount === 3) {
            return new Promise((_resolve, reject) => { rejectARead = reject; });
          }
          return Promise.resolve({
            epoch: op.terminal_id === "term-a" ? "ep-a" : "ep-b",
            from: 0,
            next: 0,
            head: 0,
            retained_from: 0,
            data: "",
            more: false,
            reset: null,
          });
        }
        throw new Error(`unexpected op: ${op.op}`);
      });

      render(TerminalPane);
      await vi.advanceTimersByTimeAsync(0);
      await tick();

      // Acquire lease on term-a (TTL = 1000ms) and verify the badge shows "mine" before switching.
      await fireEvent.click(screen.getByTestId("terminal-acquire"));
      await vi.advanceTimersByTimeAsync(0);
      await tick();
      expect(acquiredTerminalIds).toEqual(["term-a"]);
      expect(screen.getByTestId("lease-badge").getAttribute("data-lease")).toBe("mine");

      // Advance past half-TTL (600ms) so term-a's poll #2 would trigger renewal if still active.
      await vi.advanceTimersByTimeAsync(600);
      await tick();
      expect(readTerminalIds.filter((t) => t === "term-a").length).toBe(2);

      // Switch to term-b while term-a's read is still in flight.
      await fireEvent.click(screen.getByText("bash"));
      await vi.advanceTimersByTimeAsync(0);
      await tick();
      expect(screen.getByTestId("lease-badge").getAttribute("data-lease")).toBe("free");

      // Resolve term-a's delayed read with more: true — must not issue a 3rd read for term-a or acquire term-b's lease.
      releaseARead({
        epoch: "ep-a",
        from: 0,
        next: 5,
        head: 10,
        retained_from: 0,
        data: encodeB64("hello"),
        more: true,
        reset: null,
      });
      await vi.advanceTimersByTimeAsync(0);
      await tick();

      expect(readTerminalIds.filter((t) => t === "term-a").length).toBe(2);
      expect(acquiredTerminalIds).toEqual(["term-a"]);
      expect(screen.getByTestId("lease-badge").getAttribute("data-lease")).toBe("free");

      // Switch back to term-a to start poll #3 (delayed), switch away to term-b, then reject poll #3:
      // tab B's error state must remain untouched.
      await fireEvent.click(screen.getByText("zsh"));
      await vi.advanceTimersByTimeAsync(0);
      await tick();
      expect(readTerminalIds.filter((t) => t === "term-a").length).toBe(3);

      await fireEvent.click(screen.getByText("bash"));
      await vi.advanceTimersByTimeAsync(0);
      await tick();
      rejectARead(new Error("term-a disconnected"));
      await vi.advanceTimersByTimeAsync(0);
      await tick();

      expect(screen.queryByTestId("terminal-error")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("AddProjectTargets duplicate registration disposal (item 11)", () => {
  it("keeps the original target available until its own registration is removed", () => {
    const target = { ...thisComputer, id: "other-computer" };
    const remove = addProjectTargets.register(target);
    try {
      const removeDuplicate = addProjectTargets.register({ ...target });
      removeDuplicate();
      expect(addProjectTargets.get(target.id)).toBe(target);
    } finally {
      remove();
    }
    expect(addProjectTargets.get(target.id)).toBe(thisComputer);
  });

  it("does not remove a later registration when an older disposer is called twice", () => {
    const first = { ...thisComputer, id: "remote-computer" };
    const removeFirst = addProjectTargets.register(first);
    removeFirst();
    const second = { ...thisComputer, id: "remote-computer" };
    const removeSecond = addProjectTargets.register(second);
    try {
      removeFirst();
      expect(addProjectTargets.get("remote-computer")).toBe(second);
    } finally {
      removeSecond();
    }
  });
});

describe("latestChanges zero and non-positive limits (item 12)", () => {
  function policyHistory() {
    const state = initialDaemonState();
    for (const value of [25, 50, 75]) {
      recordPolicyChange(
        state,
        { id: String(value), old: state.autonomy, new: value, actor: "operator", at: value, surface: "desktop" },
        [],
      );
    }
    return state.policyHistory;
  }

  it("shows no changes when the requested history limit is zero or negative", () => {
    const history = policyHistory();
    expect(latestChanges(history, 0)).toEqual([]);
    expect(latestChanges(history, -5)).toEqual([]);
    expect(latestChanges(history, Number.NaN)).toEqual([]);
  });
});

describe("DemoOps and DemoTransport fixture fixes (items 13-15)", () => {
  function session() {
    const transport = new DemoTransport({ now: () => 1000, autoplay: false });
    return (op: DaemonOp) => transport.request("daemon_call", { op });
  }

  it("reads the same custom LAN endpoint that the fixture acknowledged", async () => {
    const call = session();
    await call({ op: "remote_config_set", lan_enabled: true, lan_bind: "127.0.0.1", lan_port: 5000, relay_enabled: false });
    expect(extractRemoteTransportSettings(await call({ op: "remote_config_get" }))).toMatchObject({
      lanEnabled: true,
      lanBind: "127.0.0.1",
      lanPort: 5000,
    });
  });

  it("reads back each role's own saved account order", async () => {
    const call = session();
    const roles = ["implementer", "reviewer"].map((role) => ({
      role,
      entries: [{ instance_id: role + "-account", model: "fast" }],
    }));
    await call({ op: "roles_set", roles });
    expect(await call({ op: "routing_order_get", role: "implementer" })).toMatchObject({ chain: roles[0], automatic: false });
    expect(await call({ op: "routing_order_get", role: "reviewer" })).toMatchObject({ chain: roles[1], automatic: false });
    expect(await call({ op: "routing_order_get", role: "planner" })).toMatchObject({ automatic: true });
  });

  it("lists a started provider turn while its approval is pending and updates status after completion", async () => {
    const call = session();
    const started = obj(await call({ op: "provider_turn_start", workflow_id: "run", input: "Review" }));
    const turnId = s(started["turn_id"]);
    const raw = obj(await call({ op: "provider_turn_list" }));
    expect(raw["turns"]).toContainEqual(
      expect.objectContaining({ turn_id: turnId, status: "running", pending_approvals: 1 }),
    );
    await call({ op: "provider_turn_cancel", turn_id: turnId });
    const after = obj(await call({ op: "provider_turn_list" }));
    expect(after["turns"]).toContainEqual(
      expect.objectContaining({ turn_id: turnId, status: "cancelled", pending_approvals: 0 }),
    );
  });
});
