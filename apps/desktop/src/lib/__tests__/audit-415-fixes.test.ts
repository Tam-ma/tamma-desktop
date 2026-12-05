import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EVENT_CHANNEL, TauriShell } from "../ipc/tauri-transport";
import type { DaemonEvent } from "../ipc/types";
import type { DaemonOp } from "../ipc/daemon-ops";
import { obj, s } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";
import FailoverChain from "../components/usage/FailoverChain.svelte";
import ProjectsRootSetting from "../components/settings/ProjectsRootSetting.svelte";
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
  deferInvoke: null as null | (() => Promise<void>),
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
    if (host.deferInvoke) await host.deferInvoke();
    if (command !== "take_update_request" || host.unavailable) throw new Error("host unavailable");
    const pending = host.pending;
    host.pending = false;
    return pending;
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

  it("suppresses pending update delivery when closed while take_update_request is in flight", async () => {
    let releaseInvoke!: () => void;
    host.pending = true;
    host.deferInvoke = () => new Promise<void>((resolve) => { releaseInvoke = resolve; });
    const events: DaemonEvent[] = [];
    const shell = new TauriShell();
    const pending = shell.subscribe((event) => events.push(event));
    await Promise.resolve();
    await Promise.resolve();
    shell.close();
    releaseInvoke();
    await pending;
    expect(host.listeners.size).toBe(0);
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
