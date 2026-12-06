// **Install** beside "How to install" (action `provider.cli.install`): the exact command shows
// first, the dial decides whether the click runs it or the person confirms, administrator rights
// and terms that bind on installing always need the person's yes, the installer runs in a
// terminal, and afterwards Tamma detects the tool again and goes on to sign-in.
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import AddProviderInstanceDialog from "./AddProviderInstanceDialog.svelte";
import ToolNotFound from "./ToolNotFound.svelte";
import { installRequest, needsConfirmation, normalizeInstallPlan } from "./providerInstall";
import { normalizeDetection } from "./providerStatus";
import { providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
const openExternal = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../../../shell/open-external", () => ({ openExternal }));

type Op = Record<string, unknown> & { op: string; driver?: unknown };

const CLAUDE_PLAN = {
  driver: "claudeAgent",
  platform: "windows",
  command: "irm https://claude.ai/install.ps1 | iex",
  argv: [String.raw`C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`, "-NoProfile", "-Command", "irm https://claude.ai/install.ps1 | iex"],
  docs_url: "https://code.claude.com/docs/en/setup",
  terms_url: "https://code.claude.com/docs/en/legal-and-compliance",
  elevated: false,
  terms_on_install: false,
  governance: { action: "provider.cli.install", decision: "run", level: 90, dial: 100 },
};

function plan(overrides: Record<string, unknown> = {}, decision = "run") {
  return { ...CLAUDE_PLAN, ...overrides, governance: { ...CLAUDE_PLAN.governance, decision } };
}

interface Fake {
  calls: Op[];
  installs: Op[];
  exited: boolean;
}

/** A daemon whose terminal prints a line and exits with `exitCode` once the install starts. */
function fakeDaemon(planReply: unknown | Error, opts: { exitCode?: number; detect?: (op: Op, fake: Fake) => unknown } = {}): Fake {
  const fake: Fake = { calls: [], installs: [], exited: false };
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) return [];
    const op = args.op as Op;
    fake.calls.push(op);
    switch (op.op) {
      case "provider_cli_install_plan":
        if (planReply instanceof Error) throw planReply;
        return planReply;
      case "provider_cli_install":
        fake.installs.push(op);
        fake.exited = true;
        return { driver: op.driver, command: "cmd", terminal: { terminal_id: "t1", epoch: "e1" } };
      case "pty_lease_acquire":
        return { fence: 1, holder: 7, ttl_ms: 30_000 };
      case "pty_read":
        return { epoch: "e1", from: 0, next: 12, data: btoa("Installed!\r\n"), more: false };
      case "pty_list":
        return { terminals: [{ terminal_id: "t1", epoch: "e1", exit: fake.exited ? { code: opts.exitCode ?? 0 } : null }] };
      case "provider_tools_refresh":
        return {};
      case "provider_detect":
        return opts.detect?.(op, fake) ?? { driver: op.driver, binary_name: "claude", installed: false, auth_state: "unknown" };
      case "provider_signins_detect":
        return { sign_ins: [] };
      default:
        return [];
    }
  });
  return fake;
}

const missing = normalizeDetection({ driver: "claudeAgent", binary_name: "claude", installed: false, auth_state: "unknown", searched: ["C:/Users/a/.local/bin"] })!;

beforeEach(() => {
  providerSettingsStore.instances = [];
  providerSettingsStore.detectionsByInstance = {};
  providerSettingsStore.detectionsByDriver = {};
  openExternal.mockClear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("the install plan", () => {
  it("reads the command, what starts, the terms and the dial's decision", () => {
    const p = normalizeInstallPlan(plan({ terms_on_install: true }, "ask"))!;
    expect(p).toMatchObject({
      driver: "claudeAgent",
      command: "irm https://claude.ai/install.ps1 | iex",
      termsUrl: "https://code.claude.com/docs/en/legal-and-compliance",
      termsOnInstall: true,
      decision: "ask",
      missing: null,
    });
    expect(p.argv).toEqual(CLAUDE_PLAN.argv);
    // An unknown decision is "ask"; a plan without a command is no plan.
    expect(normalizeInstallPlan(plan({}, "maybe"))!.decision).toBe("ask");
    expect(normalizeInstallPlan({ driver: "x" })).toBeNull();
  });

  it("asks the person to confirm above the dial, for terms that bind on installing, and as an administrator", () => {
    expect(needsConfirmation(normalizeInstallPlan(plan())!)).toBe(false);
    expect(needsConfirmation(normalizeInstallPlan(plan({}, "ask"))!)).toBe(true);
    expect(needsConfirmation(normalizeInstallPlan(plan({ terms_on_install: true }))!)).toBe(true);
    expect(needsConfirmation(normalizeInstallPlan(plan({ elevated: true }))!)).toBe(true);
  });

  it("never asks for administrator rights unless Tamma has them and the person said yes", () => {
    const p = normalizeInstallPlan(plan())!;
    expect(installRequest(p, false, true).allow_elevation).toBe(false);
    const e = normalizeInstallPlan(plan({ elevated: true }))!;
    expect(installRequest(e, true, false).allow_elevation).toBe(false);
    expect(installRequest(e, true, true)).toMatchObject({ op: "provider_cli_install", driver: "claudeAgent", confirmed: true, allow_elevation: true });
  });
});

describe("Install beside How to install", () => {
  it("shows the exact command before running, runs on the click at the dial, then detects again", async () => {
    const fake = fakeDaemon(plan());
    const onInstalled = vi.fn(async () => {});
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled });
    expect(screen.getByTestId("provider-install-docs")).toBeVisible();
    expect(await screen.findByTestId("provider-install-command")).toHaveTextContent("irm https://claude.ai/install.ps1 | iex");
    expect(fake.installs).toHaveLength(0);

    await fireEvent.click(screen.getByTestId("provider-install-btn"));
    await waitFor(() => expect(onInstalled).toHaveBeenCalledTimes(1));
    expect(fake.installs).toEqual([{ op: "provider_cli_install", driver: "claudeAgent", confirmed: false, allow_elevation: false, rows: 22, cols: 88 }]);
    expect(screen.getByTestId("provider-install-output")).toHaveTextContent("Installed!");
    // The tool PATH is read again before detecting.
    const refresh = fake.calls.findIndex((c) => c.op === "provider_tools_refresh");
    expect(refresh).toBeGreaterThan(fake.calls.findIndex((c) => c.op === "provider_cli_install"));
    expect(fake.calls[refresh]).toEqual({ op: "provider_tools_refresh", force: true });
    // Still not found afterwards: say so, and offer Install again.
    expect(await screen.findByTestId("provider-install-after")).toHaveTextContent("still can't find Claude");
    // A second try starts a fresh terminal, which reports its own exit.
    await fireEvent.click(screen.getByTestId("provider-install-btn"));
    await waitFor(() => expect(onInstalled).toHaveBeenCalledTimes(2));
    expect(fake.installs).toHaveLength(2);
  });

  it("above the dial, nothing runs until the person confirms the command", async () => {
    const fake = fakeDaemon(plan({}, "ask"));
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(screen.getByTestId("provider-install-confirm-command")).toHaveTextContent("irm https://claude.ai/install.ps1 | iex");
    expect(fake.installs).toHaveLength(0);
    await fireEvent.click(screen.getByTestId("provider-install-cancel"));
    expect(screen.queryByTestId("provider-install-confirm")).toBeNull();
    expect(fake.installs).toHaveLength(0);

    await fireEvent.click(screen.getByTestId("provider-install-btn"));
    await fireEvent.click(screen.getByTestId("provider-install-run"));
    await waitFor(() => expect(fake.installs).toHaveLength(1));
    expect(fake.installs[0]).toMatchObject({ confirmed: true, allow_elevation: false });
  });

  it("turned off in the automation settings, it can't be pressed", async () => {
    const fake = fakeDaemon(plan({}, "refuse"));
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    expect(await screen.findByTestId("provider-install-btn")).toBeDisabled();
    expect(screen.getByTestId("provider-install-refused")).toBeVisible();
    expect(fake.installs).toHaveLength(0);
  });

  it("terms that bind on installing are shown, with their link, before the person runs it", async () => {
    const fake = fakeDaemon(plan({ driver: "antigravity", command: "irm https://antigravity.google/cli/install.ps1 | iex", terms_url: "https://antigravity.google/terms/", terms_on_install: true }));
    render(ToolNotFound, { detection: { ...missing, driver: "antigravity" }, toolLabel: "Antigravity", onInstalled: async () => {} });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(screen.getByTestId("provider-install-terms-notice")).toHaveTextContent("Installing Antigravity means you accept its terms");
    await fireEvent.click(screen.getByTestId("provider-install-terms"));
    expect(openExternal).toHaveBeenCalledWith("https://antigravity.google/terms/");
    expect(fake.installs).toHaveLength(0);
    await fireEvent.click(screen.getByTestId("provider-install-run"));
    await waitFor(() => expect(fake.installs[0]).toMatchObject({ driver: "antigravity", confirmed: true }));
  });

  it("as an administrator, the installer gets those rights only after the person allows it", async () => {
    const fake = fakeDaemon(plan({ elevated: true }));
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(screen.getByTestId("provider-install-elevated")).toBeVisible();
    expect(screen.getByTestId("provider-install-run")).toBeDisabled();
    await fireEvent.click(screen.getByTestId("provider-install-allow-elevation"));
    await fireEvent.click(screen.getByTestId("provider-install-run"));
    await waitFor(() => expect(fake.installs[0]).toMatchObject({ confirmed: true, allow_elevation: true }));
  });

  it("is hidden where the provider has no official scriptable install, leaving How to install", async () => {
    const fake = fakeDaemon(new Error("Tamma has no official install command for this provider on this computer."));
    render(ToolNotFound, { detection: { ...missing, driver: "cursor" }, toolLabel: "Cursor", onInstalled: async () => {} });
    await waitFor(() => expect(fake.calls.some((c) => c.op === "provider_cli_install_plan")).toBe(true));
    expect(screen.queryByTestId("provider-install-btn")).toBeNull();
    expect(screen.getByTestId("provider-install-docs")).toBeVisible();
  });

  it("waits for Node.js when the provider installs with npm", async () => {
    fakeDaemon(plan({ driver: "gemini", command: "npm install -g @google/gemini-cli", argv: [], missing: "npm" }));
    render(ToolNotFound, { detection: { ...missing, driver: "gemini" }, toolLabel: "Gemini", onInstalled: async () => {} });
    expect(await screen.findByTestId("provider-install-btn")).toBeDisabled();
    expect(screen.getByTestId("provider-install-needs-node")).toHaveTextContent("Install Node.js first");
  });

  it("shows a failed installer's exit code", async () => {
    fakeDaemon(plan(), { exitCode: 3 });
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-after")).toHaveTextContent("exit code 3");
  });
});

describe("Add provider after Install", () => {
  it("detects the tool again and goes on to sign-in", async () => {
    const fake = fakeDaemon(plan(), {
      detect: (op, f) => ({ driver: op.driver, binary_name: "claude", installed: f.exited, version: f.exited ? "2.1.0" : null, auth_state: "required", searched: ["/x"] }),
    });
    const created = vi.fn();
    render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: created });
    await fireEvent.click(screen.getByTestId("wizard-driver-claudeAgent"));
    await fireEvent.click(screen.getByTestId("wizard-next-btn"));
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("wizard-panel-signin")).toBeVisible();
    expect(fake.installs).toHaveLength(1);
    expect(fake.calls.some((c) => c.op === "provider_account_register" && c.driver === "claudeAgent")).toBe(true);
  });
});
