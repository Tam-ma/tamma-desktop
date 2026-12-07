import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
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

it("returns to the first page after inspecting later connector accounts", async () => {
  open(op => op.op === "connector_account_list" ? {
    accounts: ["a", "b", "c", "d", "e"].map(id => ({ ...account, account_id: id, principal: { login: id } })),
  } : {});
  await fireEvent.click(await screen.findByTestId("connector-accounts-next"));
  expect(screen.getByTestId("connectors-pager")).toHaveTextContent("5–5 / 5");
  expect(screen.getByTestId("connector-e")).toBeVisible();
  await fireEvent.click(screen.getByTestId("connector-accounts-previous"));
  expect(screen.getByTestId("connectors-pager")).toHaveTextContent("1–4 / 5");
  expect(screen.queryByTestId("connector-e")).toBeNull();
  expect(screen.getByTestId("connector-a")).toBeVisible();
});

it("shows the corresponding installation help after a stack-list refusal", async () => {
  open(op => {
    if (op.op === "stack_list") throw Object.assign(new Error("Git unavailable"), { code: "GIT.NOT_FOUND" });
    return {};
  });
  await fireEvent.click(screen.getByTestId("connectors-tab-stacks"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Git unavailable");
  expect(screen.getByTestId("tool-install-help-git")).toBeVisible();
});

it("keeps a blocked draft local and navigates to the inbox only after publishing the safe replacement", async () => {
  const published: string[] = [];
  open(op => {
    if (op.op === "document_list") return { documents: [
      { envelope: { documentId: "private", revision: 1, body: { title: "Draft", note: "Bearer " + "exampleFixture" } } },
      { envelope: { documentId: "safe", revision: 2, body: { title: "Release notes" } } },
    ] };
    if (op.op === "lawh_publish_document") {
      published.push(op.document.document_id);
      return { status: "published", document_id: "safe" };
    }
    return {};
  });
  await fireEvent.click(screen.getByTestId("connectors-tab-publish"));
  await fireEvent.click(await screen.findByTestId("publish-doc-private"));
  await fireEvent.click(screen.getByTestId("publish-dest-reading_room"));
  expect(screen.getByTestId("publish-blocked")).toBeVisible();
  expect(screen.getByTestId("publish-preview")).not.toHaveTextContent("exampleFixture");
  await fireEvent.click(screen.getByTestId("publish-confirm"));
  expect(screen.getByTestId("publish-go")).toBeDisabled();
  await fireEvent.click(screen.getByTestId("publish-back"));
  await fireEvent.click(screen.getByTestId("publish-back-choose"));
  await fireEvent.click(screen.getByTestId("publish-doc-safe"));
  await fireEvent.click(screen.getByTestId("publish-dest-reading_room"));
  expect(screen.queryByTestId("publish-blocked")).toBeNull();
  await fireEvent.click(screen.getByTestId("publish-confirm"));
  await fireEvent.click(screen.getByTestId("publish-go"));
  await fireEvent.click(await screen.findByTestId("publish-open-reading"));
  expect(ui.view).toBe("inbox");
  expect(published).toEqual(["safe"]);
});
