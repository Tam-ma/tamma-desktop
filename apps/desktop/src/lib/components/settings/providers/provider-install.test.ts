// **Install** beside "How to install" (action `provider.cli.install`): the exact command shows
// first, the dial decides whether the click runs it or the person confirms, administrator rights
// and terms that bind on installing always need the person's yes, the installer runs in a
// terminal, and afterwards Tamma detects the tool again and goes on to sign-in.
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import AddProviderInstanceDialog from "./AddProviderInstanceDialog.svelte";
import ProviderInstallTerminal from "./ProviderInstallTerminal.svelte";
import ToolNotFound from "./ToolNotFound.svelte";
import { argvLine, installRequest, needsConfirmation, normalizeInstallPlan } from "./providerInstall";
import { normalizeDetection } from "./providerStatus";
import { probeProviderCli, providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
const openExternal = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../../../shell/open-external", () => ({ openExternal }));

type Op = Record<string, unknown> & { op: string; driver?: unknown };

const CLAUDE_PLAN = {
  driver: "claudeAgent",
  platform: "windows",
  command: "irm https://claude.ai/install.ps1 | iex",
  argv: [String.raw`C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`, "-Command", "irm https://claude.ai/install.ps1 | iex"],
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
function fakeDaemon(
  planReply: unknown | Error,
  opts: { exitCode?: number; detect?: (op: Op, fake: Fake) => unknown; ptyListFails?: boolean } = {},
): Fake {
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
      case "provider_cli_install_direct":
        fake.installs.push(op);
        fake.exited = true;
        return { driver: op.driver, version: "1.6.0", executable_path: "/local/bin/agy", verified: true };
      case "pty_lease_acquire":
        return { fence: 1, holder: 7, ttl_ms: 30_000 };
      case "pty_read":
        return { epoch: "e1", from: 0, next: 12, data: btoa("Installed!\r\n"), more: false };
      case "pty_list":
        if (opts.ptyListFails) throw new Error("daemon unreachable");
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

const missing = normalizeDetection({ driver: "claudeAgent", binary_name: "claude", installed: false, auth_state: "unknown", searched: ["/sample/tools"] })!;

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
    expect(p.docsUrl).toBe("https://code.claude.com/docs/en/setup");
    expect(p.npm).toBe(false);
    expect(p.node).toBeNull();
    // An unknown decision is "ask"; a plan without a command is no plan.
    expect(normalizeInstallPlan(plan({}, "maybe"))!.decision).toBe("ask");
    expect(normalizeInstallPlan({ driver: "x" })).toBeNull();
  });

  it("shows what starts as one line, quoting arguments with spaces", () => {
    expect(argvLine(["/bin/bash", "-c", "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash"])).toBe(
      '/bin/bash -c "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash"',
    );
    expect(argvLine([String.raw`C:\Program Files\nodejs\npm.cmd`, "install", "-g", 'a"b'])).toBe(
      String.raw`"C:\Program Files\nodejs\npm.cmd" install -g "a\"b"`,
    );
  });

  it("reads a Node.js that is too old, with what the provider needs and what was found", () => {
    const p = normalizeInstallPlan(plan({ missing: "node_too_old", npm: true, node: { required: "22.19", found: "v20.11.1" } }))!;
    expect(p).toMatchObject({ missing: "node_too_old", npm: true, node: { required: "22.19", found: "v20.11.1" } });
    expect(normalizeInstallPlan(plan({ missing: "node_too_old", node: { required: "22.19" } }))!.node).toEqual({ required: "22.19", found: null });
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
    expect(await screen.findByTestId("provider-install-after")).toHaveTextContent("Tamma can't find Claude. Check the installer's output above first");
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

describe("what the person sees around the install", () => {
  it("shows exactly what starts beside the documented command, and links the page it comes from", async () => {
    fakeDaemon(plan());
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    expect(await screen.findByTestId("provider-install-argv")).toHaveTextContent(
      String.raw`C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -Command "irm https://claude.ai/install.ps1 | iex"`,
    );
    await fireEvent.click(screen.getByTestId("provider-install-source"));
    expect(openExternal).toHaveBeenCalledWith("https://code.claude.com/docs/en/setup");
  });

  it("without /bin/bash, a curl | bash install can't be pressed and says why", async () => {
    fakeDaemon(plan({ platform: "linux", command: "curl -fsSL https://claude.ai/install.sh | bash", argv: [], missing: "bash" }));
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled: async () => {} });
    expect(await screen.findByTestId("provider-install-btn")).toBeDisabled();
    expect(screen.getByTestId("provider-install-needs-bash")).toHaveTextContent("Claude's installer runs under bash, and this computer has no /bin/bash");
    expect(screen.queryByTestId("provider-install-argv")).toBeNull();
  });

  it("says which Node.js the provider needs and which one this computer has", async () => {
    fakeDaemon(plan({ driver: "pi", command: "npm install -g --ignore-scripts @earendil-works/pi-coding-agent", npm: true, missing: "node_too_old", node: { required: "22.19", found: "v20.11.1" } }));
    render(ToolNotFound, { detection: { ...missing, driver: "pi" }, toolLabel: "Pi", onInstalled: async () => {} });
    expect(await screen.findByTestId("provider-install-btn")).toBeDisabled();
    expect(screen.getByTestId("provider-install-needs-node")).toHaveTextContent("Pi needs Node.js 22.19 or newer, and this computer has v20.11.1");
  });

  it("a failed npm install says npm stopped and what to look for in its output", async () => {
    fakeDaemon(plan({ driver: "gemini", command: "npm install -g @google/gemini-cli", npm: true }), { exitCode: 243 });
    render(ToolNotFound, { detection: { ...missing, driver: "gemini" }, toolLabel: "Gemini", onInstalled: async () => {} });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-after")).toHaveTextContent("npm stopped (exit code 243). npm's messages are above. EACCES");
  });

  it("a detection that fails afterwards is shown, not left unhandled", async () => {
    fakeDaemon(plan());
    const onInstalled = vi.fn(async () => {
      throw new Error("detect broke");
    });
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-error")).toHaveTextContent("Tamma couldn't look for Claude again: detect broke");
    // Only the failure: never also "can't find", which nobody checked.
    expect(screen.getByTestId("provider-install-after")).toHaveTextContent("The installer finished.");
    expect(screen.getByTestId("provider-install-after")).not.toHaveTextContent("can't find");
    expect(screen.getByTestId("provider-install-btn")).toBeEnabled();
  });

  it("a terminal that can't be read stops showing Installing… and says Tamma lost the installer", async () => {
    fakeDaemon(plan(), { ptyListFails: true });
    const onInstalled = vi.fn(async () => {});
    render(ToolNotFound, { detection: missing, toolLabel: "Claude", onInstalled });
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-after", {}, { timeout: 6000 })).toHaveTextContent(
      "Tamma lost contact with the installer (daemon unreachable). It may still be running, and Tamma can't find Claude yet.",
    );
    expect(screen.getByTestId("provider-install-terminal")).toHaveAttribute("data-running", "false");
    expect(screen.queryByTestId("provider-install-stop")).toBeNull();
    expect(onInstalled).toHaveBeenCalledTimes(1);
  }, 10_000);

  it("the terminal gives up after its reads fail in a row, and not before", async () => {
    fakeDaemon(plan(), { ptyListFails: true });
    const onLost = vi.fn();
    const onExit = vi.fn();
    render(ProviderInstallTerminal, { terminalId: "t1", toolLabel: "Claude", command: "x", pollMs: 5, maxFailures: 3, onExit, onLost });
    await waitFor(() => expect(onLost).toHaveBeenCalledWith("daemon unreachable"));
    expect(onLost).toHaveBeenCalledTimes(1);
    expect(onExit).not.toHaveBeenCalled();
    const reads = vi.mocked(daemon.request).mock.calls.filter(([, a]) => (a as { op?: Op }).op?.op === "pty_list").length;
    expect(reads).toBe(3);
  });

  it("offers direct verified install when supported and honors terms confirmation", async () => {
    const fake = fakeDaemon(plan({ driver: "antigravity", terms_on_install: true, direct_supported: true }));
    const onInstalled = vi.fn(async () => {});
    render(ToolNotFound, { detection: { ...missing, driver: "antigravity" }, toolLabel: "Antigravity", onInstalled });
    const directBtn = await screen.findByTestId("provider-install-direct-btn");
    await fireEvent.click(directBtn);
    expect(await screen.findByTestId("provider-install-direct-confirm")).toHaveTextContent("Download the official Antigravity binary");
    expect(screen.getByTestId("provider-install-terms-notice")).toBeVisible();
    await fireEvent.click(screen.getByTestId("provider-install-run"));
    await waitFor(() => expect(onInstalled).toHaveBeenCalledTimes(1));
    expect(fake.installs).toContainEqual({
      op: "provider_cli_install_direct",
      driver: "antigravity",
      confirmed: true,
      allow_elevation: false,
    });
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

describe("a check that fails after Install", () => {
  it("is an error from the strict probe, and only from it", async () => {
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("daemon unreachable"));
    expect(await probeProviderCli({ driver: "claudeAgent", daemonOnline: true })).toBeNull();
    await expect(probeProviderCli({ driver: "claudeAgent", daemonOnline: true, strict: true })).rejects.toThrow("daemon unreachable");
    await expect(probeProviderCli({ driver: "claudeAgent", daemonOnline: false, strict: true })).rejects.toThrow("isn't connected");
  });

  it("shows in Add provider as a failed check, not as not found", async () => {
    const fake = fakeDaemon(plan(), {
      detect: (op, f) => {
        if (f.exited) throw new Error("detection crashed");
        return { driver: op.driver, binary_name: "claude", installed: false, auth_state: "unknown", searched: ["/x"] };
      },
    });
    render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: () => {} });
    await fireEvent.click(screen.getByTestId("wizard-driver-claudeAgent"));
    await fireEvent.click(screen.getByTestId("wizard-next-btn"));
    await fireEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-error")).toHaveTextContent(/couldn't look for .+ again: detection crashed/);
    expect(screen.getByTestId("provider-install-after")).not.toHaveTextContent("can't find");
    expect(fake.installs).toHaveLength(1);
    expect(fake.calls.some((c) => c.op === "provider_account_register")).toBe(false);
  });
});
