import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectorCatalogId } from "../../connectors/model";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import ConnectorConnectDialog from "./ConnectorConnectDialog.svelte";

const resources = { resources: [{ id: "repo:one", label: "First" }, { id: "repo:two", label: "Second" }] };
const account = { account: { account_id: "bound", principal: { login: "example" } } };

function open(catalogId: ConnectorCatalogId) {
  render(ConnectorConnectDialog, { props: { open: true, catalogId, onClose: () => {}, onConnected: () => {} } });
}

async function submit() {
  await fireEvent.click(screen.getByTestId("connector-dialog-submit"));
}

async function enterToken() {
  await fireEvent.input(await screen.findByTestId("connector-secret-input"), { target: { value: "sample-input" } });
  await submit();
}

afterEach(() => { cleanup(); ui.notice = null; vi.restoreAllMocks(); });

describe("first connector sync", () => {
  it("validates all Jira fields in order and leaves the account unbound", async () => {
    const request = vi.spyOn(daemon, "request");
    open("jira");
    await submit();
    expect(await screen.findByRole("alert")).toHaveTextContent("Enter your Site URL first");
    await fireEvent.input(screen.getByTestId("connector-host-input"), { target: { value: "example.invalid" } });
    await submit();
    expect(screen.getByRole("alert")).toHaveTextContent("Enter your account email first");
    await fireEvent.input(screen.getByTestId("connector-username-input"), { target: { value: "user@example.invalid" } });
    await submit();
    expect(screen.getByRole("alert")).toHaveTextContent("Paste your api token first");
    expect(request).not.toHaveBeenCalled();
  });

  it.each([
    ["CONNECTOR.AUTH.EXPIRED", "GitLab rejected that token"],
    ["CONNECTOR.OFFLINE", "Couldn't reach GitLab"],
    ["CONNECTOR.SCOPE.DENIED", "permissions GitLab requires"],
    ["CONNECTOR.THROTTLED", "GitLab asked us to slow down"],
  ])("shows the provider's recovery message for %s during binding", async (code, message) => {
    vi.spyOn(daemon, "request").mockRejectedValue({ code });
    open("gitlab");
    await enterToken();
    expect(await screen.findByRole("alert")).toHaveTextContent(message);
    expect(screen.queryByTestId("connect-signed-in")).toBeNull();
    expect(screen.getByTestId("connector-dialog-submit")).toBeEnabled();
  });

  it.each([
    ["CONNECTOR.OFFLINE", "", "Couldn’t reach GitLab"],
    ["CONNECTOR.AUTH.EXPIRED", "", "Reconnect the account"],
    ["CONNECTOR.THROTTLED", "", "GitLab asked us to slow down"],
    ["OTHER", "Stream unavailable", "Stream unavailable"],
    ["OTHER", "", "Some streams for repo:two could not sync"],
  ])("shows completed and partial resources separately for %s %s", async (code, message, diagnosis) => {
    const onClose = vi.fn();
    const request = vi.spyOn(daemon, "request").mockResolvedValueOnce(account).mockResolvedValueOnce(resources)
      .mockResolvedValueOnce({ partial: false }).mockResolvedValueOnce({ partial: true, errors: [{ code, message }] });
    render(ConnectorConnectDialog, { props: { open: true, catalogId: "gitlab", onClose, onConnected: () => {} } });
    await enterToken();
    expect(await screen.findByText(/Signed in as example/)).toBeInTheDocument();
    const first = await screen.findByRole("checkbox", { name: "First" });
    expect(first).not.toBeChecked();
    expect(screen.getByTestId("connector-sync-start")).toBeDisabled();
    await fireEvent.click(first);
    await fireEvent.click(screen.getByRole("checkbox", { name: "Second" }));
    await fireEvent.input(screen.getByTestId("connector-custom-resource"), { target: { value: "two" } });
    await fireEvent.click(screen.getByTestId("connector-sync-start"));
    expect(await screen.findByRole("alert")).toHaveTextContent(diagnosis);
    expect(screen.getByText("Synced 1 of 2 items.")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
    expect(ui.notice).toMatchObject({ level: "error", message: expect.stringContaining(diagnosis) });
    expect(request.mock.calls.slice(2)).toEqual(["repo:one", "repo:two"].map(resource =>
      ["daemon_call", { op: { op: "connector_sync_run", account_id: "bound", resource } }]));
  });

  it("offers a usable Linear fallback when project discovery fails and closes on full sync success", async () => {
    const onClose = vi.fn();
    const request = vi.spyOn(daemon, "request").mockResolvedValueOnce(account).mockRejectedValueOnce(new Error("List unavailable"))
      .mockResolvedValueOnce({ changed: 2 });
    render(ConnectorConnectDialog, { props: { open: true, catalogId: "linear", onClose, onConnected: () => {} } });
    await enterToken();
    expect(await screen.findByRole("alert")).toHaveTextContent("List unavailable");
    expect(screen.getByRole("checkbox", { name: "All Linear teams & projects" })).toBeChecked();
    await fireEvent.click(screen.getByTestId("connector-sync-start"));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(request).toHaveBeenLastCalledWith("daemon_call", { op: { op: "connector_sync_run", account_id: "bound", resource: "linear" } });
    expect(ui.notice).toEqual({ level: "info", message: "Synced linear." });
  });

  it("suggests the open project's repo first, leaves everything unchecked, filters by search, confirms and closes on sync", async () => {
    const onClose = vi.fn();
    const prevProjects = daemon.state.projects;
    const prevActive = daemon.state.activeProjectId;
    daemon.state.projects = [{ id: "proj-test", name: "tamma-test", scratch: false, branch: "main", pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
    daemon.state.activeProjectId = "proj-test";
    try {
      const request = vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
        if (cmd === "gh_cli_status") return { available: false, loggedIn: false, login: null, host: "github.com" };
        if (cmd !== "daemon_call" || !args || !("op" in args)) throw new Error("unexpected " + cmd);
        const op = args.op;
        if (op.op === "connector_account_bind") return account;
        if (op.op === "connector_account_resources") {
          return {
            resources: [
              { id: "repo:other/alpha", label: "other/alpha", kind: "repo", description: "Other repo", repo_id: 11 },
              { id: "repo:Tam-ma/tamma-test", label: "Tam-ma/tamma-test", kind: "repo", description: "Test repo", repo_id: 22 },
            ],
          };
        }
        if (op.op === "project_repos_list") {
          return { repos: [{ name: "tamma-test", path: "/tmp/tamma-test", default_branch: "main", remote_url: "https://github.com/Tam-ma/tamma-test.git", state: "active" }] };
        }
        if (op.op === "connector_project_repo_get") return { confirmed: null };
        if (op.op === "connector_project_repo_confirm") return { confirmed: { project_id: "proj-test", host: "github.com", repo: "Tam-ma/tamma-test" } };
        if (op.op === "connector_sync_run") return { changed: 1, partial: false };
        throw new Error("unexpected op " + op.op);
      });

      render(ConnectorConnectDialog, { props: { open: true, catalogId: "github", onClose, onConnected: () => {} } });
      await enterToken();

      const boxes = await screen.findAllByRole("checkbox");
      expect(boxes).toHaveLength(2);
      // Open project's repo is sorted first with a "This project" badge, and nothing is pre-ticked.
      expect(boxes[0]).toHaveAttribute("data-testid", "connector-resource-repo:Tam-ma/tamma-test");
      expect(boxes[0]).not.toBeChecked();
      expect(boxes[1]).not.toBeChecked();
      expect(screen.getByTestId("connector-resource-project-badge")).toHaveTextContent("This project");

      // Search filters the list cleanly.
      await fireEvent.input(screen.getByTestId("connector-resource-search"), { target: { value: "tamma-test" } });
      expect(screen.getAllByRole("checkbox")).toHaveLength(1);
      await fireEvent.click(screen.getByTestId("connector-resource-repo:Tam-ma/tamma-test"));
      await fireEvent.click(screen.getByTestId("connector-sync-start"));

      await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
      expect(request).toHaveBeenCalledWith("daemon_call", {
        op: { op: "connector_project_repo_confirm", project_id: "proj-test", host: "github.com", repo: "Tam-ma/tamma-test", repo_id: 22 },
      });
      expect(request).toHaveBeenCalledWith("daemon_call", {
        op: { op: "connector_sync_run", account_id: "bound", resource: "repo:Tam-ma/tamma-test", project_id: "proj-test" },
      });
      expect(ui.notice).toEqual({ level: "info", message: "Synced repo:Tam-ma/tamma-test." });
    } finally {
      daemon.state.projects = prevProjects;
      daemon.state.activeProjectId = prevActive;
    }
  });
});
