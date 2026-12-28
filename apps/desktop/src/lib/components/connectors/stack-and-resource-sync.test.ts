import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { announcer } from "../../a11y/announcer.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import ConnectorsView from "./ConnectorsView.svelte";

beforeEach(() => { daemon.connection.phase = "connected"; ui.notice = null; });
afterEach(() => { cleanup(); announcer.reset(); vi.restoreAllMocks(); });

it.each([
  ["jira", "jira_project:KEY", "jira_project:DOC", 3],
  ["github_projects", "github_project:PROJECT_ID", "github_project:18", undefined],
  ["gitlab", "repo:owner/repository", "repo:example/docs", 0],
] as const)("syncs the first resource for %s and uses the new saved cursor for the next sync", async (kind, hint, resource, changed) => {
  let synced = false;
  const sent: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "connector_account_list") return { accounts: [{ kind, account_id: "work", auth_status: "ok" }] };
    if (op.op === "connector_account_status") return { sync: synced ? [{ resource }] : [] };
    if (op.op === "connector_sync_run" && op.account_id === "work") {
      sent.push(op.resource);
      synced = true;
      return { changed };
    }
    throw new Error("Unexpected connector action");
  });
  render(ConnectorsView);
  const input = await screen.findByPlaceholderText(hint);
  const sync = screen.getByTestId("connector-sync-first-work");
  expect(sync).toBeDisabled();
  await fireEvent.input(input, { target: { value: "   " } });
  expect(sync).toBeDisabled();
  await fireEvent.input(input, { target: { value: " " + resource + " " } });
  await fireEvent.click(sync);
  const next = await screen.findByTestId("connector-sync-work-" + resource);
  expect(ui.notice).toEqual({ level: "info", message: typeof changed === "number"
    ? i18n.t("connectors.changed", { resource, count: changed }) : i18n.t("connectors.synced", { resource }) });
  await fireEvent.click(next);
  expect(sent).toEqual([resource, resource]);
});

it.each([
  ["paused", "Rebase needed"], ["paused", null], ["merged", null],
] as const)("updates only the requested stack when merge returns %s (%s)", async (status, reason) => {
  const initial = { stack_id: "docs", name: "Documentation", status: "interrupted", legs: [{ branch: "first", pr_number: 3, merge_state: "merged" }, { branch: "second" }] };
  const untouched = { stack_id: "site", name: "Website", status: "open", legs: [] };
  const merged: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    if (args.op.op === "connector_account_list") return { accounts: [] };
    if (args.op.op === "stack_list") return { stacks: [initial, untouched] };
    if (args.op.op === "stack_merge" && args.op.confirmed) {
      merged.push(args.op.stack_id);
      return { status, reason, reconciled: ["second"], stack: { ...initial, status } };
    }
    throw new Error("Unexpected stack request");
  });
  render(ConnectorsView);
  await fireEvent.click(screen.getByTestId("connectors-tab-stacks"));
  const row = await screen.findByTestId("stack-docs");
  expect(within(row).getByTestId("leg-first")).toHaveTextContent("PR #3");
  expect(within(row).getByTestId("leg-second")).not.toHaveTextContent("PR #");
  await fireEvent.click(within(row).getByTestId("stack-merge"));
  await fireEvent.click(within(row).getByTestId("stack-merge-cancel"));
  expect(merged).toEqual([]);
  await fireEvent.click(within(row).getByTestId("stack-merge"));
  await fireEvent.click(within(row).getByTestId("stack-merge-confirm"));
  expect(await screen.findByTestId("merge-note")).toHaveTextContent(status === "merged"
    ? i18n.t("connectors.stack.merged", { count: 1 }) : i18n.t("connectors.stack.paused", { reason: reason ?? "—" }));
  expect(row).toHaveAttribute("data-status", status);
  expect(screen.getByTestId("stack-site")).toHaveAttribute("data-status", "open");
  expect(merged).toEqual(["docs"]);
});

it("removes one synced repository locally without disconnecting the account", async () => {
  let synced = ["repo:acme/keep", "repo:acme/drop"];
  const removed: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "connector_account_list") return { accounts: [{ kind: "github", account_id: "work", host: "github.com", login: "alice", auth_status: "ok" }] };
    if (op.op === "connector_account_status") return { sync: synced.map((resource) => ({ resource })) };
    if (op.op === "connector_sync_remove" && op.account_id === "work") {
      removed.push(op.resource);
      synced = synced.filter((r) => r !== op.resource);
      return { removed: true, account_id: "work", resource: op.resource, removed_cursors: 1, removed_cached_rows: 2 };
    }
    throw new Error("Unexpected connector action " + op.op);
  });
  render(ConnectorsView);
  const dropBtn = await screen.findByTestId("connector-sync-remove-work-repo:acme/drop");
  await fireEvent.click(dropBtn);
  expect(removed).toEqual(["repo:acme/drop"]);
  expect(await screen.findByTestId("connector-sync-work-repo:acme/keep")).toBeInTheDocument();
  expect(screen.queryByTestId("connector-sync-work-repo:acme/drop")).toBeNull();
  expect(screen.getByTestId("connector-work")).toBeInTheDocument();
  expect(ui.notice).toEqual({
    level: "info",
    message: i18n.t("connectors.syncRemoved", { resource: "repo:acme/drop", provider: i18n.t("connectors.kind.github") }),
  });
});

it("lets a person confirm, change, and remove a project repository for an already-connected account", async () => {
  const prevProjects = daemon.state.projects;
  daemon.state.projects = [
    { id: "proj-1", name: "tamma-test", scratch: false, branch: "main", pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false },
  ];
  const calls: string[] = [];
  try {
    vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
      if (!("op" in args)) throw new Error("Unexpected host request");
      const op = args.op;
      calls.push(op.op);
      if (op.op === "connector_account_list") return { accounts: [{ kind: "github", account_id: "work", host: "github.com", login: "alice", auth_status: "ok" }] };
      if (op.op === "connector_account_status") return { sync: [] };
      if (op.op === "connector_project_repo_list") return { repos: [] };
      if (op.op === "connector_project_local_only_list") return { projects: [] };
      if (op.op === "project_repos_list") {
        return { repos: [{ name: "tamma-test", path: "/tmp/tamma-test", default_branch: "main", remote_url: "https://github.com/Tam-ma/tamma-test.git", state: "active" }] };
      }
      if (op.op === "connector_project_repo_confirm") {
        return { confirmed: { project_id: op.project_id, host: op.host ?? "github.com", repo: op.repo } };
      }
      if (op.op === "connector_project_repo_remove") {
        return { project_id: op.project_id, removed: true };
      }
      throw new Error("Unexpected connector action " + op.op);
    });
    render(ConnectorsView);
    const confirmBtn = await screen.findByTestId("connector-project-repo-confirm-proj-1");
    expect(confirmBtn).toHaveTextContent("Confirm Tam-ma/tamma-test");
    await fireEvent.click(confirmBtn);
    expect(await screen.findByTestId("connector-project-repo-confirmed-proj-1")).toHaveTextContent("github.com/Tam-ma/tamma-test");

    await fireEvent.click(screen.getByTestId("connector-project-repo-remove-proj-1"));
    expect(await screen.findByTestId("connector-project-repo-confirm-proj-1")).toBeInTheDocument();
    expect(calls).toContain("connector_project_repo_confirm");
    expect(calls).toContain("connector_project_repo_remove");
  } finally {
    daemon.state.projects = prevProjects;
  }
});

it("shows remembered local-only mode in Settings > Connectors and lets the person undo it", async () => {
  const prevProjects = daemon.state.projects;
  daemon.state.projects = [
    { id: "proj-local", name: "local-proj", scratch: false, branch: "main", pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false },
  ];
  let localOnly = true;
  const setCalls: { project_id: string; local_only: boolean }[] = [];
  try {
    vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
      if (!("op" in args)) throw new Error("Unexpected host request");
      const op = args.op;
      if (op.op === "connector_account_list") return { accounts: [{ kind: "github", account_id: "work", host: "github.com", login: "alice", auth_status: "ok" }] };
      if (op.op === "connector_account_status") return { sync: [] };
      if (op.op === "connector_project_repo_list") return { repos: [] };
      if (op.op === "connector_project_local_only_list") return { projects: localOnly ? ["proj-local"] : [] };
      if (op.op === "project_repos_list") {
        return { repos: [{ name: "local-proj", path: "/tmp/local-proj", default_branch: "main", remote_url: "https://github.com/acme/local-proj.git", state: "active" }] };
      }
      if (op.op === "connector_project_local_only_set") {
        localOnly = op.local_only;
        setCalls.push({ project_id: op.project_id, local_only: op.local_only });
        return { project_id: op.project_id, local_only: op.local_only };
      }
      throw new Error("Unexpected connector action " + op.op);
    });
    render(ConnectorsView);
    expect(await screen.findByTestId("connector-project-local-only-proj-local")).toHaveTextContent("Work only on this computer");
    await fireEvent.click(screen.getByTestId("connector-project-local-only-undo-proj-local"));
    expect(setCalls).toEqual([{ project_id: "proj-local", local_only: false }]);
    expect(await screen.findByTestId("connector-project-repo-confirm-proj-local")).toBeInTheDocument();
  } finally {
    daemon.state.projects = prevProjects;
  }
});
