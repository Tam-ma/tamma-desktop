import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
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

function proposal(kept: string[]) {
  const untrack = [".env", "web/node_modules/"].filter((p) => !kept.includes(p));
  return {
    workflow_id: "wf-1", gitignore_added: ["*.env", "node_modules/"], untrack,
    secret_warning: untrack.includes(".env"), findings: [],
  };
}

describe("repository check in Projects", () => {
  let sent: DaemonOp[];
  let status: Record<string, unknown>;

  beforeEach(() => {
    resetStore();
    sent = [];
    status = { state: "done", outcome: "clean", counts: { secret: 0, generated: 0, local: 0 }, tracked_secret: 0 };
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "repo_hygiene_status":
        case "repo_hygiene_run":
          return { project_id: op.project_id, ...status } as never;
        case "repo_hygiene_proposal":
        case "repo_hygiene_keep":
          return proposal(op.op === "repo_hygiene_keep" ? [op.path] : []) as never;
        case "repo_hygiene_replaced":
          return { project_id: op.project_id, state: "done", outcome: "clean", counts: { secret: 0, generated: 0, local: 0 }, tracked_secret: 0, secret_to_replace: 0 } as never;
        default: return {} as never;
      }
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("shows the latest outcome, and a tracked secret with the replace-it warning", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    const row = await screen.findByTestId("repo-hygiene-shop");
    await waitFor(() => expect(row.dataset["outcome"]).toBe("clean"));
    expect(screen.getByTestId("repo-hygiene-chip").textContent).toBe("All clear");

    applyStoredEvents(daemon.state, [{
      seq: "9", event_id: "e9", type: "REPO.HYGIENE.RECORDED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: { projectId: "shop", workflowId: "wf-1", outcome: "secret-tracked-rotate", secret: 1, generated: 0, local: 2, trackedSecret: 1 },
    } as never], false, []);
    await waitFor(() => expect(row.dataset["outcome"]).toBe("secret-tracked-rotate"));
    expect(row.textContent).toContain("A secret file is in git");
    expect(screen.getByTestId("repo-hygiene-warning").textContent).toContain("Replace that secret where it was issued");

    status = { state: "done", outcome: "needs-you", counts: { secret: 0, generated: 3, local: 1 }, tracked_secret: 0 };
    await userEvent.click(screen.getByRole("button", { name: "Check now" }));
    await waitFor(() => expect(row.dataset["outcome"]).toBe("needs-you"));
    expect(row.textContent).toContain("3 generated");
    expect(sent.find((op) => op.op === "repo_hygiene_run")).toMatchObject({ project_id: "shop", trigger: "chat-request" });
  });

  it("shows the suggested changes, keeps a file tracked, and records a replaced secret", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    status = { state: "waiting", workflow_id: "wf-1", outcome: "secret-tracked", counts: { secret: 1, generated: 1, local: 0 }, tracked_secret: 1 };
    render(ProjectsSection, { show: "projects" });
    const row = await screen.findByTestId("repo-hygiene-shop");
    await waitFor(() => expect(row.dataset["outcome"]).toBe("needs-you"));
    await userEvent.click(screen.getByRole("button", { name: "Show changes" }));
    await waitFor(() => expect(screen.getByTestId("repo-hygiene-rules").textContent).toContain("+ node_modules/"));
    expect(screen.getByTestId("repo-hygiene-untrack").textContent).toContain(".env");
    expect(sent.find((op) => op.op === "repo_hygiene_proposal")).toMatchObject({ workflow_id: "wf-1" });

    await userEvent.click(screen.getAllByRole("button", { name: "Keep tracked" })[0]!);
    await waitFor(() => expect(screen.getByTestId("repo-hygiene-untrack").textContent).not.toContain(".env"));
    expect(sent.find((op) => op.op === "repo_hygiene_keep")).toMatchObject({ workflow_id: "wf-1", path: ".env" });

    status = { state: "done", outcome: "secret-tracked-rotate", counts: { secret: 0, generated: 0, local: 0 }, tracked_secret: 0, secret_to_replace: 1, rules_added: 1, files_untracked: 1 };
    await userEvent.click(screen.getByRole("button", { name: "Check now" }));
    await waitFor(() => expect(row.dataset["outcome"]).toBe("secret-tracked-rotate"));
    expect(screen.getByTestId("repo-hygiene-warning")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /replaced/i }));
    await waitFor(() => expect(row.dataset["outcome"]).toBe("clean"));
    expect(sent.find((op) => op.op === "repo_hygiene_replaced")).toMatchObject({ project_id: "shop" });
  });

  it("switching project asks for a project-opened check", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    daemon.state.activeProjectId = "shop";
    daemon.selectProject("farm");
    await waitFor(() => expect(sent.some((op) => op.op === "repo_hygiene_run" && op.project_id === "farm" && op.trigger === "project-opened")).toBe(true));
  });
});
