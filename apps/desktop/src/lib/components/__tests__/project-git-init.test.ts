/**
 * "Make this a Git repo" in Settings → Projects: shown only for a project without Git, it runs
 * `git init` in that project's folder (`project_git_init`, the project id only) as the person's
 * own request, and the project then reports Git without being added again. Refusals are plain
 * messages in the UI's language.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import type { Project, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";

const project = (id: string, name: string, git?: boolean): Project => ({
  id, name, registered: true, scratch: false, branch: null, pr: null, status: "idle",
  currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
  ...(git === undefined ? {} : { git }),
});

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
}

describe("Settings → Projects: Make this a Git repo", () => {
  let sent: DaemonOp[];
  /** Which projects' folders have Git, as the daemon would read them. */
  let hasGit: Record<string, boolean>;
  let refuse: string | null;

  beforeEach(() => {
    resetStore();
    i18n.setLocale("en");
    sent = [];
    hasGit = { notes: false, shop: true, legacy: false };
    refuse = null;
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "project_git_status":
          return { project_id: op.project_id, git: hasGit[op.project_id] ?? false, branch: null } as never;
        case "project_git_init":
          if (refuse) throw new TransportError(refuse, "refused");
          hasGit[op.project_id] = true;
          return { project_id: op.project_id, git: true, branch: "main", git_identity_warning: null } as never;
        case "project_jev_reasoning_get":
          return { project_id: op.project_id, enabled: false } as never;
        default:
          return {} as never;
      }
    });
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    i18n.setExperimental([]);
    resetStore();
  });

  it("shows the action only for a project without Git, and makes it a repository", async () => {
    daemon.state.projects = [project("notes", "Notes", false), project("shop", "Shop", true)];
    render(ProjectsSection, { props: { show: "projects" } });
    const button = screen.getByTestId("project-git-init-notes");
    expect(button).toHaveTextContent(en["project.git.init.action"]);
    expect(screen.queryByTestId("project-git-init-shop")).toBeNull();

    await userEvent.click(button);
    // The project id only: no path, and no dial question (the person's own click).
    expect(sent.filter((op) => op.op === "project_git_init")).toEqual([{ op: "project_git_init", project_id: "notes" }]);
    await waitFor(() => expect(screen.queryByTestId("project-git-init-notes")).toBeNull());
    expect(daemon.state.projects.find((p) => p.id === "notes")?.git).toBe(true);
    expect(screen.getByRole("status")).toHaveTextContent(en["project.git.init.done"].replace("{name}", "Notes"));
  });

  it("asks the daemon about a project it hasn't said about yet", async () => {
    daemon.state.projects = [project("legacy", "Legacy"), project("shop", "Shop")];
    render(ProjectsSection, { props: { show: "projects" } });
    expect(await screen.findByTestId("project-git-init-legacy")).toBeInTheDocument();
    expect(sent).toContainEqual({ op: "project_git_status", project_id: "legacy" });
    await waitFor(() => expect(daemon.state.projects.find((p) => p.id === "shop")?.git).toBe(true));
    expect(screen.queryByTestId("project-git-init-shop")).toBeNull();
  });

  it("lights up when Tamma records the repository (from chat, say)", async () => {
    daemon.state.projects = [project("notes", "Notes", false)];
    render(ProjectsSection, { props: { show: "projects" } });
    expect(screen.getByTestId("project-git-init-notes")).toBeInTheDocument();
    const event = {
      seq: "9001", event_id: "ev-9001", type: "PROJECT.REGISTRATION.RECORDED", schema_version: 1,
      recorded_at: "2026-12-03T00:00:00Z", correlation_id: "c-9001",
      payload: { project_id: "notes", projectId: "notes", name: "Notes", registered: true, git: true, branch: "main" },
      tags: [{ key: "projectId", value: "notes" }],
    } as StoredEvent;
    applyStoredEvents(daemon.state, [event], false, []);
    await waitFor(() => expect(screen.queryByTestId("project-git-init-notes")).toBeNull());
    expect(daemon.state.projects[0]?.branch).toBe("main");
  });

  it.each([
    ["PROJECT.INSIDE_REPOSITORY", "project.git.error.insideRepo"],
    ["PROJECT.ALREADY_GIT", "project.git.error.already"],
    ["PROJECT.FOLDER_REFUSED", "project.add.folderRefused"],
    ["PROJECT.GIT_INIT_FAILED", "project.git.error.init"],
  ] as const)("shows %s as a plain message", async (code, key) => {
    refuse = code;
    daemon.state.projects = [project("notes", "Notes", false)];
    render(ProjectsSection, { props: { show: "projects" } });
    await userEvent.click(screen.getByTestId("project-git-init-notes"));
    expect(await screen.findByRole("alert")).toHaveTextContent(en[key]);
    expect(screen.getByRole("alert").textContent).not.toMatch(/-32\d{3}|refused/);
    expect(screen.getByTestId("project-git-init-notes")).toBeEnabled();
  });

  it("speaks Arabic", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    daemon.state.projects = [project("notes", "Notes", false)];
    render(ProjectsSection, { props: { show: "projects" } });
    expect(screen.getByTestId("project-git-init-notes")).toHaveTextContent(ar["project.git.init.action"]);
  });
});
