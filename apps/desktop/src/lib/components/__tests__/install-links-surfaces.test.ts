/**
 * End-to-end surface tests for non-provider tool install links:
 * - Project add/open when git is missing (AddProjectPrompt)
 * - Settings → Projects / Worktrees when git is missing (ProjectsSection)
 * - GitHub / forge connect when gh is missing (ConnectorConnectDialog)
 * - Settings → Tools on this computer when git/node/npm/gh are missing (SystemToolsPanel)
 * - Node/npm checks in the provider wizard (AddProviderInstanceDialog) and run completion (RunCompletionCard)
 * - Arabic localization and the invariant that nothing auto-runs.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../../i18n/catalog.ar";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import type { Project, RunCompletionItem, SystemToolDetection } from "../../ipc/types";
import { THIS_COMPUTER, type AddProjectTarget } from "../../shell/add-project-target.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { SYSTEM_TOOL_INSTALLS } from "../../tools/install-links";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import ConnectorConnectDialog from "../connectors/ConnectorConnectDialog.svelte";
import ProjectsSection from "../settings/ProjectsSection.svelte";
import SystemToolsPanel from "../settings/SystemToolsPanel.svelte";
import AddProviderInstanceDialog from "../settings/providers/AddProviderInstanceDialog.svelte";
import { providerSettingsStore } from "../settings/providers/providerStore.svelte";
import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";
import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";

const tauri = vi.hoisted(() => ({
  invoke: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(async () => null),
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: tauri.invoke,
  isTauri: () => false,
}));

function resetStore(platform: string | null = "macos"): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.connection.platform = platform;
  daemon.state.live = { state: "connected", daemon: null, reason: null };
}

function makeProject(id: string, name: string, git?: boolean): Project {
  return {
    id,
    name,
    registered: true,
    scratch: false,
    branch: null,
    pr: null,
    status: "idle",
    currentTask: "",
    activeSubThreads: 0,
    pendingDecisions: 0,
    completed: false,
    ...(git === undefined ? {} : { git }),
  };
}

describe("non-provider missing-tool install surfaces", () => {
  let openedUrls: string[];
  let cliInstallCalls: number;
  let ghConnectCalls: number;

  beforeEach(() => {
    resetStore("macos");
    i18n.setExperimental([]);
    i18n.setLocale("en");
    openedUrls = [];
    cliInstallCalls = 0;
    ghConnectCalls = 0;
    tauri.invoke.mockReset();
    tauri.invoke.mockResolvedValue(null);
    providerSettingsStore.instances = [];
    providerSettingsStore.detectionsByDriver = {};
    providerSettingsStore.detectionsByInstance = {};
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    i18n.setExperimental([]);
    resetStore("macos");
  });

  it("shows Git install docs and OS commands on AddProjectPrompt when git is missing, and never auto-runs", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "cli_install") {
        cliInstallCalls += 1;
        return null as never;
      }
      if (cmd === "projects_root_get") return { path: "/home/dev/projects", isDefault: true } as never;
      if (cmd === "project_clone_preview") return { path: "/home/dev/projects/demo" } as never;
      if (cmd === "project_clone") {
        throw new TransportError("GIT.NOT_FOUND", "Tamma couldn't find git on this computer.");
      }
      return {} as never;
    });

    render(AddProjectPrompt, { props: { initial: "url", initialTarget: THIS_COMPUTER } });
    await userEvent.type(screen.getByTestId("add-project-url"), "https://github.com/octocat/demo.git");
    await userEvent.click(screen.getByTestId("add-project-url-submit"));

    const help = await screen.findByTestId("tool-install-help-git");
    expect(within(help).getByTestId("tool-install-docs-git")).toHaveTextContent("How to install Git");
    expect(help).toHaveTextContent("xcode-select --install");
    expect(help).toHaveTextContent("brew install git");
    // Nothing opened or ran automatically.
    expect(openedUrls).toEqual([]);
    expect(cliInstallCalls).toBe(0);

    // Person clicks the official install link.
    await userEvent.click(within(help).getByTestId("tool-install-docs-git"));
    expect(openedUrls).toEqual([SYSTEM_TOOL_INSTALLS.git.byOs.macos.docsUrl]);
  });

  it("shows Windows winget command on AddProjectPrompt when local folder hits PROJECT.GIT_UNREADABLE", async () => {
    resetStore("windows");
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "daemon_call" && (args as { op: DaemonOp }).op.op === "project_add") {
        throw new TransportError("PROJECT.GIT_UNREADABLE", "git unreadable");
      }
      return {} as never;
    });

    render(AddProjectPrompt, { props: { initial: "folder" } });
    await userEvent.type(screen.getByTestId("add-project-path"), "D:\\Profiles\\dev\\app");
    await userEvent.click(screen.getByTestId("add-project-path-submit"));

    const help = await screen.findByTestId("tool-install-help-git");
    expect(help).toHaveTextContent("winget install --id Git.Git -e");
    expect(openedUrls).toEqual([]);
    await userEvent.click(within(help).getByTestId("tool-install-docs-git"));
    expect(openedUrls).toEqual([SYSTEM_TOOL_INSTALLS.git.byOs.windows.docsUrl]);
  });

  it("shows Git install link in Settings → Projects and Settings → Worktrees when git is missing", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "daemon_call") {
        const op = (args as { op: DaemonOp }).op;
        if (op.op === "project_git_init") {
          throw new TransportError("GIT.NOT_FOUND", "git missing");
        }
        if (op.op === "worktree_list") {
          throw new TransportError("INTERNAL", "Git workspaces are unavailable: system git was not found at daemon start");
        }
        if (op.op === "project_jev_reasoning_get") {
          return { project_id: op.project_id, enabled: false } as never;
        }
      }
      return {} as never;
    });

    daemon.state.projects = [makeProject("notes", "Notes", false)];
    const { unmount } = render(ProjectsSection, { props: { show: "projects" } });
    await userEvent.click(screen.getByTestId("project-git-init-notes"));
    const projHelp = await screen.findByTestId("tool-install-help-git");
    expect(within(projHelp).getByTestId("tool-install-docs-git")).toHaveAttribute(
      "data-href",
      SYSTEM_TOOL_INSTALLS.git.byOs.macos.docsUrl,
    );
    expect(openedUrls).toEqual([]);
    unmount();

    render(ProjectsSection, { props: { show: "worktrees" } });
    const wtHelp = await screen.findByTestId("tool-install-help-git");
    expect(within(wtHelp).getByTestId("tool-install-docs-git")).toHaveTextContent("How to install Git");
    expect(openedUrls).toEqual([]);
  });

  it("shows GitHub CLI (gh) install docs and commands in ConnectorConnectDialog when gh is missing", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "gh_cli_status") {
        return {
          available: false,
          loggedIn: false,
          login: null,
          host: "github.com",
          searched: ["/usr/bin", "/opt/homebrew/bin"],
        } as never;
      }
      if (cmd === "connector_connect_gh_cli") {
        ghConnectCalls += 1;
        return {} as never;
      }
      return {} as never;
    });

    render(ConnectorConnectDialog, {
      props: {
        open: true,
        catalogId: "github",
        onClose: () => {},
        onConnected: () => {},
      },
    });

    const box = await screen.findByTestId("gh-cli-not-found");
    expect(box).toHaveTextContent("GitHub CLI (gh) wasn't found on this computer.");
    expect(box).toHaveTextContent("/opt/homebrew/bin");
    expect(box).toHaveTextContent("brew install gh");
    expect(openedUrls).toEqual([]);
    expect(ghConnectCalls).toBe(0);

    await userEvent.click(within(box).getByTestId("tool-install-docs-gh"));
    expect(openedUrls).toEqual([SYSTEM_TOOL_INSTALLS.gh.byOs.macos.docsUrl]);
  });

  it("shows install docs for missing git, node, npm, and gh in Settings SystemToolsPanel without auto-running", async () => {
    const missing: SystemToolDetection[] = [
      { id: "git", binaryName: "git", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
      { id: "node", binaryName: "node", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
      { id: "npm", binaryName: "npm", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
      { id: "gh", binaryName: "gh", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
    ];
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "detect_system_tools") return missing as never;
      return {} as never;
    });

    render(SystemToolsPanel);
    for (const id of ["git", "node", "npm", "gh"] as const) {
      const help = await screen.findByTestId(`tool-install-help-${id}`);
      const link = within(help).getByTestId(`tool-install-docs-${id}`);
      expect(link).toHaveAttribute("data-href", SYSTEM_TOOL_INSTALLS[id].byOs.macos.docsUrl);
    }
    expect(openedUrls).toEqual([]);
    expect(cliInstallCalls).toBe(0);

    await userEvent.click(screen.getByTestId("tool-install-docs-node"));
    expect(openedUrls).toEqual([SYSTEM_TOOL_INSTALLS.node.byOs.macos.docsUrl]);
  });

  it("shows Linux distro commands as text only (no copy or run button)", () => {
    resetStore("linux");
    render(ToolInstallHelp, { props: { tool: "git", os: "linux" } });
    const help = screen.getByTestId("tool-install-help-git");
    expect(help).toHaveTextContent("sudo apt install git");
    expect(help).toHaveTextContent("sudo dnf install git");
    expect(within(help).queryByTestId("tool-install-copy-git")).toBeNull();
    expect(within(help).getByTestId("tool-install-docs-git")).toHaveAttribute(
      "data-href",
      SYSTEM_TOOL_INSTALLS.git.byOs.linux.docsUrl,
    );
  });

  it("shows Node.js install help in AddProviderInstanceDialog when an npm agent needs node and keeps Choose the file", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      if (cmd === "detect_system_tools") {
        return [
          { id: "node", binaryName: "node", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
          { id: "npm", binaryName: "npm", installed: false, searched: ["/usr/bin"], checkedAtMs: 1 },
        ] as never;
      }
      if (cmd === "daemon_call") {
        const op = (args as { op: DaemonOp }).op;
        if (op.op === "provider_acp_agents") {
          return [
            {
              id: "demo-agent",
              name: "Demo Agent",
              binary: "demo-agent",
              install: "npm install -g demo-agent",
            },
          ] as never;
        }
        if (op.op === "provider_detect") {
          return {
            driver: "acpRegistry:demo-agent",
            binary_name: "demo-agent",
            binary_path: null,
            installed: false,
            version: null,
            auth_state: "unknown",
            auth_detail: "Not found",
            searched: ["/usr/bin"],
            checked_at_ms: 1,
          } as never;
        }
      }
      return {} as never;
    });

    render(AddProviderInstanceDialog, {
      props: {
        open: true,
        existingIds: new Set<string>(),
        onCreated: () => {},
      },
    });

    // Pick the ACP agent from the dropdown.
    const picker = await screen.findByTestId("add-provider-registry-select");
    await waitFor(() => expect(within(picker).getByText(/Demo Agent/)).toBeInTheDocument());
    await userEvent.selectOptions(picker, "acpRegistry:demo-agent");
    await userEvent.click(screen.getByTestId("wizard-next-btn"));

    // Both "Choose the file…" and Node.js install guidance appear; nothing auto-runs.
    expect(await screen.findByTestId("provider-binary-choose")).toBeInTheDocument();
    const nodeHelp = await screen.findByTestId("tool-install-help-node");
    expect(nodeHelp).toHaveTextContent("brew install node");
    expect(openedUrls).toEqual([]);
  });

  it("shows Node.js install help on RunCompletionCard when a check fails because node wasn't found", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd === "open_external") {
        openedUrls.push((args as { url: string }).url);
        return null as never;
      }
      return {} as never;
    });

    const completion: RunCompletionItem = {
      kind: "completion",
      id: "comp-1",
      workflowId: "wf-1",
      projectId: "proj-1",
      verdict: "not_finished",
      summary: "Checks failed",
      checks: [{ id: "test", ok: false, reason: "`node` was not found on the system path" }],
      askedItems: [],
      nextStep: null,
      at: 1,
    };

    render(RunCompletionCard, { props: { completion } });
    const help = await screen.findByTestId("tool-install-help-node");
    expect(within(help).getByTestId("tool-install-docs-node")).toHaveAttribute(
      "data-href",
      SYSTEM_TOOL_INSTALLS.node.byOs.macos.docsUrl,
    );
    expect(openedUrls).toEqual([]);
  });

  it("gives each copy button a distinct accessible name and announces copy success and failure", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>(async () => {});
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    render(ToolInstallHelp, { props: { tool: "git", os: "macos" } });
    const xcodeBtn = screen.getByRole("button", {
      name: "Copy Git install command: xcode-select --install",
    });
    const brewBtn = screen.getByRole("button", {
      name: "Copy Git install command: brew install git",
    });
    expect(xcodeBtn).toBeInTheDocument();
    expect(brewBtn).toBeInTheDocument();

    const status = screen.getByTestId("tool-install-copy-status-git");
    expect(status).toHaveAttribute("role", "status");
    expect(status).toHaveAttribute("aria-live", "polite");

    await userEvent.click(brewBtn);
    expect(writeText).toHaveBeenCalledWith("brew install git");
    await waitFor(() => expect(status).toHaveTextContent("Copied brew install git to clipboard."));

    // Clicking the same command again clears and re-writes the live region so screen readers re-announce.
    const seenTexts: string[] = [];
    const observer = new MutationObserver(() => {
      seenTexts.push(status.textContent ?? "");
    });
    observer.observe(status, { childList: true, characterData: true, subtree: true });
    await userEvent.click(brewBtn);
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(seenTexts).toContain(""));
    await waitFor(() => expect(seenTexts.at(-1)).toBe("Copied brew install git to clipboard."));
    observer.disconnect();

    writeText.mockRejectedValueOnce(new Error("denied"));
    await userEvent.click(xcodeBtn);
    await waitFor(() =>
      expect(status).toHaveTextContent("Couldn't copy xcode-select --install. Select the command above to copy it manually."),
    );
  });

  it("clears the live-region status when the copy feedback timer resets", async () => {
    vi.useFakeTimers();
    try {
      const writeText = vi.fn<(text: string) => Promise<void>>(async () => {});
      Object.defineProperty(navigator, "clipboard", {
        value: { writeText },
        configurable: true,
      });

      render(ToolInstallHelp, { props: { tool: "git", os: "macos" } });
      const brewBtn = screen.getByRole("button", {
        name: "Copy Git install command: brew install git",
      });
      const status = screen.getByTestId("tool-install-copy-status-git");

      await fireEvent.click(brewBtn);
      await vi.advanceTimersByTimeAsync(0);
      expect(status).toHaveTextContent("Copied brew install git to clipboard.");

      await vi.advanceTimersByTimeAsync(1500);
      expect(status.textContent?.trim()).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });

  it("ignores a pending clipboard write and schedules no timer after unmount", async () => {
    vi.useFakeTimers();
    try {
      let resolveWrite!: () => void;
      const writeText = vi.fn<(text: string) => Promise<void>>(
        () =>
          new Promise<void>((resolve) => {
            resolveWrite = resolve;
          }),
      );
      Object.defineProperty(navigator, "clipboard", {
        value: { writeText },
        configurable: true,
      });

      const { unmount } = render(ToolInstallHelp, { props: { tool: "git", os: "macos" } });
      const brewBtn = screen.getByRole("button", {
        name: "Copy Git install command: brew install git",
      });

      await fireEvent.click(brewBtn);
      await vi.advanceTimersByTimeAsync(0);
      expect(writeText).toHaveBeenCalledTimes(1);

      unmount();
      resolveWrite();
      await vi.advanceTimersByTimeAsync(0);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders Arabic labels while keeping install commands LTR", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(ToolInstallHelp, { props: { tool: "git", os: "macos" } });
    const help = screen.getByTestId("tool-install-help-git");
    expect(within(help).getByTestId("tool-install-docs-git")).toHaveTextContent(
      ar["tool.install.docs"].replace("{tool}", "Git"),
    );
    const cmds = within(help).getAllByTestId("tool-install-command-git");
    expect(cmds.length).toBeGreaterThan(0);
    for (const el of cmds) expect(el).toHaveAttribute("dir", "ltr");
  });
});

// Keep type import used so strict typecheck stays happy if extended.
export type _TargetCheck = AddProjectTarget;
