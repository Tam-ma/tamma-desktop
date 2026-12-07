import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { parseSecretHookStatus, secretHookLine } from "../../stores/secret-hook";
import ProjectsSection from "../settings/ProjectsSection.svelte";

const project = (id: string, name: string): Project => ({
  id, name, registered: true, scratch: false, branch: null, pr: null, status: "idle",
  currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
});

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
}

type Hook = { project: boolean | null; state: string | null; reason: string | null };

describe("pre-commit secret check in Projects", () => {
  let sent: DaemonOp[];
  let global: boolean;
  let hooks: Record<string, Hook>;
  let refuseSets: boolean;

  const answer = () => ({
    enabled: global,
    projects: Object.fromEntries(Object.entries(hooks).map(([id, h]) => {
      const enabled = h.project ?? global;
      return [id, { ...h, enabled }];
    })),
  });

  beforeEach(() => {
    resetStore();
    sent = [];
    global = true;
    refuseSets = false;
    hooks = {
      shop: { project: null, state: "installed", reason: null },
      farm: { project: null, state: "refused", reason: "hooks-path-husky" },
    };
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "secret_hook_status":
          return answer() as never;
        case "secret_hook_set":
          if (refuseSets) throw new Error("only the person can change this");
          global = op.enabled;
          for (const h of Object.values(hooks)) if (h.state !== "refused" && h.project === null) h.state = global ? "installed" : "off";
          return answer() as never;
        case "project_secret_hook_set": {
          const h = hooks[op.project_id]!;
          h.project = op.enabled;
          h.state = (op.enabled ?? global) ? "installed" : "off";
          return answer() as never;
        }
        case "project_git_status":
          return { project_id: op.project_id, git: op.project_id !== "notes" } as never;
        case "repo_hygiene_status":
          return { project_id: op.project_id, state: "done", outcome: "clean", counts: { secret: 0, generated: 0, local: 0 }, tracked_secret: 0 } as never;
        default: return {} as never;
      }
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("shows the global switch on, each project's state, and why one was refused", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    render(ProjectsSection, { show: "projects" });
    const globalSwitch = await screen.findByRole("switch", { name: "Block secret files in my own commits" }) as HTMLInputElement;
    await waitFor(() => expect(globalSwitch.disabled).toBe(false));
    expect(globalSwitch.checked).toBe(true);
    expect(screen.getByTestId("secret-hook-state-shop").textContent).toBe("On");
    expect(screen.getByTestId("secret-hook-state-farm").textContent).toContain("husky");
    expect(screen.getByTestId("secret-hook-state-farm").className).toContain("text-warn");
    expect(JSON.stringify(sent)).not.toContain("path");
  });

  it("a project without Git has no hook switch", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("notes", "Notes")];
    render(ProjectsSection, { show: "projects" });
    await screen.findByTestId("secret-hook-row-shop");
    await waitFor(() => expect(screen.queryByTestId("project-git-init-notes")).not.toBeNull());
    expect(screen.queryByTestId("secret-hook-row-notes")).toBeNull();
  });

  it("refreshes a newly initialized project's hook while installation finishes", async () => {
    const notes = { ...project("notes", "Notes"), git: false };
    daemon.state.projects = [notes];
    const noteHook: Hook = { project: null, state: "no-git", reason: null };
    hooks["notes"] = noteHook;
    render(ProjectsSection, { show: "projects" });
    const makeGit = await screen.findByTestId("project-git-init-notes");
    await waitFor(() => expect(sent).toContainEqual({ op: "secret_hook_status" }));
    const reads = () => sent.filter((op) => op.op === "secret_hook_status").length;
    const previous = reads();

    await userEvent.click(makeGit);
    await waitFor(() => expect(reads()).toBeGreaterThan(previous));
    expect(screen.getByTestId("secret-hook-state-notes").textContent).toBe("Not a Git repo");
    noteHook.state = "installed";
    await waitFor(() => expect(screen.getByTestId("secret-hook-state-notes").textContent).toBe("On"), { timeout: 2500 });
  });

  it("turns the check off for every project, and one project back on by itself", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    const globalSwitch = await screen.findByRole("switch", { name: "Block secret files in my own commits" }) as HTMLInputElement;
    await waitFor(() => expect(globalSwitch.disabled).toBe(false));
    await userEvent.click(globalSwitch);
    await waitFor(() => expect(screen.getByTestId("secret-hook-row-shop").dataset["state"]).toBe("off"));
    expect(sent).toContainEqual({ op: "secret_hook_set", enabled: false });
    const own = screen.getByRole("switch", { name: "Block secret files in commits to Shop" }) as HTMLInputElement;
    expect(own.checked).toBe(false);

    await userEvent.click(own);
    await waitFor(() => expect(screen.getByTestId("secret-hook-row-shop").dataset["state"]).toBe("installed"));
    expect(sent).toContainEqual({ op: "project_secret_hook_set", project_id: "shop", enabled: true });
    expect(own.checked).toBe(true);

    await userEvent.click(screen.getByTestId("secret-hook-follow-shop"));
    await waitFor(() => expect(screen.getByTestId("secret-hook-row-shop").dataset["state"]).toBe("off"));
    expect(sent).toContainEqual({ op: "project_secret_hook_set", project_id: "shop", enabled: null });
    expect(screen.queryByTestId("secret-hook-follow-shop")).toBeNull();
  });

  it("a refused change shows the error and keeps the switch as it was", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    refuseSets = true;
    render(ProjectsSection, { show: "projects" });
    const globalSwitch = await screen.findByRole("switch", { name: "Block secret files in my own commits" }) as HTMLInputElement;
    await waitFor(() => expect(globalSwitch.disabled).toBe(false));
    await userEvent.click(globalSwitch);
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("only the person"));
    expect(globalSwitch.checked).toBe(true);
  });

  it("parses codes only, and reads an odd answer as on", () => {
    expect(parseSecretHookStatus({})).toEqual({ enabled: true, projects: {} });
    const parsed = parseSecretHookStatus({ enabled: false, projects: { p: { project: "x", enabled: true, state: "chained" } } });
    expect(parsed.projects["p"]).toEqual({ project: null, enabled: true, state: "chained", reason: null });
    expect(secretHookLine(parsed.projects["p"])?.key).toBe("secretHook.state.chained");
    expect(secretHookLine({ project: null, enabled: true, state: "refused", reason: "unknown-code" })).toEqual({ key: "secretHook.state.failed", warn: true });
    expect(secretHookLine(undefined)).toBeNull();
  });
});
