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
