import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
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
    const request = vi.spyOn(daemon, "request").mockResolvedValueOnce(account).mockResolvedValueOnce(resources)
      .mockResolvedValueOnce({ partial: false }).mockResolvedValueOnce({ partial: true, errors: [{ code, message }] });
    open("gitlab");
    await enterToken();
    expect(await screen.findByText(/Signed in as example/)).toBeInTheDocument();
    const first = await screen.findByRole("checkbox", { name: "First" });
    expect(first).toBeChecked();
    await fireEvent.click(first);
    expect(screen.getByTestId("connector-sync-start")).toBeDisabled();
    await fireEvent.click(first);
    await fireEvent.click(screen.getByRole("checkbox", { name: "Second" }));
    await fireEvent.input(screen.getByTestId("connector-custom-resource"), { target: { value: "two" } });
    await fireEvent.click(screen.getByTestId("connector-sync-start"));
    expect(await screen.findByRole("alert")).toHaveTextContent(diagnosis);
    expect(screen.getByText("Synced 1 of 2 items.")).toBeInTheDocument();
    expect(ui.notice).toMatchObject({ level: "error", message: expect.stringContaining(diagnosis) });
    expect(request.mock.calls.slice(2)).toEqual(["repo:one", "repo:two"].map(resource =>
      ["daemon_call", { op: { op: "connector_sync_run", account_id: "bound", resource } }]));
  });

  it("offers a usable Linear fallback when project discovery fails", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValueOnce(account).mockRejectedValueOnce(new Error("List unavailable"))
      .mockResolvedValueOnce({ changed: 2 });
    open("linear");
    await enterToken();
    expect(await screen.findByRole("alert")).toHaveTextContent("List unavailable");
    expect(screen.getByRole("checkbox", { name: "All Linear teams & projects" })).toBeChecked();
    await fireEvent.click(screen.getByTestId("connector-sync-start"));
    expect(await screen.findByText("Synced linear.")).toBeInTheDocument();
    expect(request).toHaveBeenLastCalledWith("daemon_call", { op: { op: "connector_sync_run", account_id: "bound", resource: "linear" } });
    expect(ui.notice).toEqual({ level: "info", message: "Synced linear." });
  });
});
