import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import ConnectorConnectDialog from "./ConnectorConnectDialog.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("rechecks the CLI and recovers when it disappears between detection and consent", async () => {
  let available = false;
  let removed = true;
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd === "gh_cli_status") return { available, loggedIn: available, login: available ? "reader" : null, host: "github.com", searched: [] };
    if (cmd === "connector_connect_gh_cli") {
      if (removed) throw Object.assign(new Error("GitHub CLI unavailable"), { code: "CONNECTOR.GH_CLI_UNAVAILABLE" });
      return { account: { account_id: "work", principal: { login: "reader" } } };
    }
    if (cmd === "daemon_call" && "op" in args && args.op.op === "connector_account_resources" && args.op.account_id === "work") {
      return { resources: [{ id: "repo", label: "Team repository", description: "Shared release notes" }] };
    }
    throw new Error("Unexpected command " + cmd);
  });
  render(ConnectorConnectDialog, { props: { open: true, catalogId: "github", onClose: () => {}, onConnected: () => {} } });
  expect(await screen.findByTestId("gh-cli-not-found")).toBeVisible();
  available = true;
  await fireEvent.click(screen.getByTestId("connector-gh-cli-refresh"));
  await fireEvent.click(await screen.findByTestId("connector-gh-cli"));
  await fireEvent.click(screen.getByTestId("connector-gh-cli-confirm"));
  expect(await screen.findByRole("alert")).toHaveTextContent("GitHub CLI unavailable");
  expect(screen.getByTestId("tool-install-help-gh")).toBeVisible();
  removed = false;
  await fireEvent.click(screen.getByTestId("connector-gh-cli-confirm"));
  expect(await screen.findByText("Shared release notes")).toBeVisible();
  expect(screen.getByRole("checkbox", { name: /Team repository/ })).toBeChecked();
});
