import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import ConnectorsView from "./ConnectorsView.svelte";

function open(reply: (op: DaemonOp) => unknown) {
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd !== "daemon_call" || !("op" in args)) throw new Error("Unexpected command");
    return reply(args.op);
  });
  render(ConnectorsView);
}
const account = { kind: "linear", account_id: "issues", auth_status: "ok", principal: { login: "team" } };
beforeEach(() => { daemon.connection.phase = "connected"; ui.notice = null; });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("keeps the original account when a disconnect is canceled and refreshes its health after a probe", async () => {
  open(op => {
    if (op.op === "connector_account_list") return { accounts: [account] };
    if (op.op === "connector_account_status") {
      if (op.probe) throw new Error("Probe offline");
      return { probe: { ok: true } };
    }
    throw new Error("Unexpected action");
  });
  const row = await screen.findByTestId("connector-issues");
  await waitFor(() => expect(row).toHaveAttribute("data-health", "healthy"));
  await fireEvent.click(screen.getByTestId("connector-disconnect-issues"));
  await fireEvent.click(screen.getByTestId("connector-disconnect-cancel-issues"));
  expect(screen.queryByTestId("connector-disconnect-confirm-issues")).toBeNull();
  await fireEvent.click(screen.getByTestId("connector-probe-issues"));
  await waitFor(() => expect(row).toHaveAttribute("data-health", "degraded"));
  expect(row).toHaveTextContent("Probe offline");
  await fireEvent.click(screen.getByTestId("connector-reconnect-issues"));
  expect(await screen.findByRole("dialog")).toHaveTextContent(/Linear/);
});

it.each([
  ["CONNECTOR.OFFLINE", "Couldn’t reach Linear"], ["CONNECTOR.AUTH.EXPIRED", "Reconnect the account"],
  ["CONNECTOR.THROTTLED", "Linear asked us to slow down"], ["other", "Some streams for linear could not sync"],
])("keeps a partial first sync visible and updates the cursor for %s", async (code, message) => {
  let resource = "";
  open(op => {
    if (op.op === "connector_account_list") return { accounts: [account] };
    if (op.op === "connector_account_status") return { sync: resource ? [{ resource, stale: true }] : [] };
    if (op.op === "connector_sync_run") { resource = op.resource; return { partial: true, errors: [{ code }] }; }
    throw new Error("Unexpected action");
  });
  await fireEvent.click(await screen.findByTestId("connector-sync-first-issues"));
  expect(await screen.findByTestId("connector-sync-issues-linear")).toBeEnabled();
  expect(screen.getByTestId("connector-issues")).toHaveAttribute("data-health", "stale");
  expect(ui.notice).toMatchObject({ level: "error", message: expect.stringContaining(message) });
});

it("shows individual list errors in the corresponding tab", async () => {
  open(op => { throw new Error(op.op + " unavailable"); });
  expect(await screen.findByRole("alert")).toHaveTextContent("connector_account_list unavailable");
  await fireEvent.click(screen.getByTestId("connectors-tab-stacks"));
  expect(await screen.findByRole("alert")).toHaveTextContent("stack_list unavailable");
  expect(screen.getByTestId("stacks-empty")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("connectors-tab-publish"));
  expect(await screen.findByRole("alert")).toHaveTextContent("document_list unavailable");
});

it("requires another confirmation after a refused Linear publication and renders the eventual receipt", async () => {
  const submissions: string[] = [];
  open(op => {
    switch (op.op) {
      case "connector_account_list": return { accounts: [account] };
      case "connector_account_status": return {};
      case "document_list": return { documents: [{ envelope: { documentId: "d", revision: 4, body: { title: "Release" } } }] };
      case "linear_doc_publish":
        submissions.push(op.linear_project_id);
        if (submissions.length === 1) throw new Error("Publication refused");
        return { status: "published", publication: { publication_id: "publication-42" } };
      default: throw new Error("Unexpected action");
    }
  });
  await fireEvent.click(screen.getByTestId("connectors-tab-publish"));
  await fireEvent.click(await screen.findByTestId("publish-doc-d"));
  await fireEvent.click(screen.getByTestId("publish-back-choose"));
  await fireEvent.click(screen.getByTestId("publish-doc-d"));
  await fireEvent.click(screen.getByTestId("publish-dest-linear"));
  expect(screen.getByTestId("publish-preview")).toHaveTextContent("Release");
  await fireEvent.input(screen.getByTestId("publish-linear-project"), { target: { value: " team " } });
  await fireEvent.click(screen.getByTestId("publish-confirm"));
  await fireEvent.click(screen.getByTestId("publish-go"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Publication refused");
  await fireEvent.click(screen.getByTestId("publish-recover"));
  await fireEvent.click(screen.getByTestId("publish-dest-linear"));
  expect(screen.getByTestId("publish-go")).toBeDisabled();
  await fireEvent.click(screen.getByTestId("publish-confirm"));
  await fireEvent.click(screen.getByTestId("publish-go"));
  expect(await screen.findByTestId("publish-receipt")).toHaveTextContent("publication-42");
  expect(submissions).toEqual(["team", "team"]);
  await fireEvent.click(screen.getByTestId("publish-another"));
  expect(screen.getByTestId("publish-flow")).toHaveAttribute("data-step", "select");
});
