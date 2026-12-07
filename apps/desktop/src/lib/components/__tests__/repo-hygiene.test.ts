import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";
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
  let inbox: Record<string, unknown>[] = [];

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
        case "task_inbox":
          return { tasks: inbox } as never;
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

  it("shows an agent's blocked commit and one waiting for an OK, never a file name", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    await screen.findByTestId("repo-hygiene-shop");
    expect(screen.queryByTestId("commit-push-shop")).toBeNull();
    const recorded = (seq: string, payload: Record<string, unknown>) => applyStoredEvents(daemon.state, [{
      seq, event_id: `e${seq}`, type: "REPO.COMMIT_PUSH.RECORDED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: { projectId: "shop", secret: 0, generated: 0, local: 0, files: 2, push: false, ...payload },
    } as never], false, []);

    recorded("20", { workflowId: "wf-2", outcome: "blocked-secret", secret: 1 });
    const blocked = await screen.findByTestId("commit-push-shop");
    expect(blocked.dataset["outcome"]).toBe("blocked-secret");
    expect(blocked.textContent).toContain("A secret file was staged");
    expect(screen.getByTestId("commit-push-warning").textContent).toContain("never opens them");
    await userEvent.click(screen.getByRole("button", { name: "Check the repository" }));
    expect(sent.find((op) => op.op === "repo_hygiene_run")).toMatchObject({ project_id: "shop", trigger: "chat-request" });

    recorded("21", { workflowId: "wf-3", outcome: "waiting-approval" });
    await waitFor(() => expect(screen.getByTestId("commit-push-shop").dataset["outcome"]).toBe("waiting-approval"));
    expect(screen.getByTestId("commit-push-shop").textContent).toContain("2 staged files wait for your OK");
    // An older run's record never replaces the newer one.
    recorded("22", { workflowId: "wf-2", outcome: "blocked-secret" });
    expect(daemon.state.commitPush["shop"]?.workflowId).toBe("wf-3");

    recorded("23", { workflowId: "wf-3", outcome: "committed" });
    await waitFor(() => expect(screen.queryByTestId("commit-push-shop")).toBeNull());
  });

  it("marks an agent's commit question so its card says what was checked", () => {
    applyStoredEvents(daemon.state, [{
      seq: "30", event_id: "e30", type: "LAWH.DECISION.PUBLISHED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: {
        decisionId: "task-cp", source: "task", projectId: "shop", workflowId: "wf-3", taskKind: "action",
        title: "Commit the agent's changes?", summary: "Commit 2 staged files.", url: "", severity: "normal", options: [],
        subject: { kind: "git-commit-push", id: "approve", files: 2 },
      },
    } as never], false, []);
    expect(daemon.state.decisions.find((d) => d.id === "task-cp")?.commitPush).toBe(true);
  });

  it("says what was checked on a push-only card: the commits, not staged files", () => {
    applyStoredEvents(daemon.state, [{
      seq: "31", event_id: "e31", type: "LAWH.DECISION.PUBLISHED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: {
        decisionId: "task-push", source: "task", projectId: "shop", workflowId: "wf-p", taskKind: "action",
        title: "Push the agent's commits?", summary: "Push 2 commits to its remote.", url: "", severity: "normal", options: [],
        subject: { kind: "git-commit-push", id: "approve", files: 2, commit: false, push: true },
      },
    } as never], false, []);
    const card = daemon.state.decisions.find((d) => d.id === "task-push")!;
    expect(card.commitPushOnly).toBe(true);
    render(DecisionCard, { props: { decision: card } });
    const note = screen.getByTestId("commit-push-note").textContent ?? "";
    expect(note).toContain("commits to push");
    expect(note).not.toContain("staged");
  });

  it("says a push-only run waits for an OK without counting staged files", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    await screen.findByTestId("repo-hygiene-shop");
    applyStoredEvents(daemon.state, [{
      seq: "40", event_id: "e40", type: "REPO.COMMIT_PUSH.RECORDED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: { projectId: "shop", workflowId: "wf-9", outcome: "waiting-approval", secret: 0, generated: 0, local: 0, files: 0, push: true },
    } as never], false, []);
    const row = await screen.findByTestId("commit-push-shop");
    expect(row.textContent).toContain("An agent's push waits for your OK");
    expect(row.textContent).not.toContain("staged files");
  });

  it("names the changed hook files on the hooks card, from the task inbox only", async () => {
    const effects: { type: string; workflowIds?: string[] }[] = [];
    applyStoredEvents(daemon.state, [{
      seq: "50", event_id: "e50", type: "LAWH.DECISION.PUBLISHED", tags: [], at: "2026-12-01T00:00:00Z",
      payload: {
        decisionId: "task-hooks", source: "task", projectId: "shop", workflowId: "wf-h", taskKind: "action",
        title: "Run the commit hooks the agent changed?", summary: "The agent changed 1 file its commit hooks use.",
        url: "", severity: "normal", options: [],
        subject: { kind: "git-commit-push", id: "hooks", files: 1 },
      },
    } as never], false, effects as never);
    const card = daemon.state.decisions.find((d) => d.id === "task-hooks")!;
    expect(card.commitPushHooks).toBe(true);
    expect(card.hookFiles).toBeUndefined();
    expect(effects).toContainEqual({ type: "tasks.refresh", workflowIds: ["wf-h"] });

    inbox = [{
      task_id: "task-hooks", kind: "action", state: "pending", revision: 1, project_id: "shop", workflow_id: "wf-h",
      title: "Run the commit hooks the agent changed?", summary: "The agent changed 1 file its commit hooks use.",
      subject: {
        kind: "git-commit-push", id: "hooks", files: 1, hook_files: [".husky/pre-commit"], hook_level: 85,
        hook_commands: {
          hooks: ["pre-commit"], level: 85,
          commands: [
            { hook: "pre-commit", via: [".husky/pre-commit"], command: "npx lint-staged", action_id: "shell.run", level: 85 },
            { hook: "pre-commit", via: [".husky/pre-commit", "lint-staged *.ts"], command: "eslint --fix staged-file", action_id: "shell.run", level: 85 },
          ],
          opaque: [{ hook: "pre-commit", via: [".pre-commit-config.yaml"], code: "remote_repo" }],
        },
      },
    }];
    await daemon.refreshTasks({ state: "pending", workflowId: "wf-h" });
    const loaded = daemon.state.decisions.find((d) => d.id === "task-hooks")!;
    expect(loaded.hookFiles).toEqual([".husky/pre-commit"]);
    expect(loaded.hookCommands?.map((c) => c.command)).toEqual(["npx lint-staged", "eslint --fix staged-file"]);
    expect(loaded.hookOpaque).toBe(1);
    expect(loaded.hookLevel).toBe(85);
    expect(loaded.commitPushHooks).toBe(true);
    render(DecisionCard, { props: { decision: loaded } });
    expect(screen.getByTestId("commit-push-hooks").textContent).toContain("decline to go ahead with the commit or push without running any hook");
    expect(screen.getByTestId("commit-push-hook-commands").textContent).toContain("eslint --fix staged-file");
    expect(screen.getByTestId("commit-push-hook-commands").textContent).toContain("Level 85");
    expect(screen.getByTestId("commit-push-hook-opaque").textContent).toContain("1");
    expect(screen.getByTestId("commit-push-hook-files").textContent).toContain(".husky/pre-commit");
    expect(screen.queryByTestId("commit-push-note")).toBeNull();
    inbox = [];
  });

  it("switching project asks for a project-opened check", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    daemon.state.activeProjectId = "shop";
    daemon.selectProject("farm");
    await waitFor(() => expect(sent.some((op) => op.op === "repo_hygiene_run" && op.project_id === "farm" && op.trigger === "project-opened")).toBe(true));
  });
});
