import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { ROLE_IDS } from "../../settings/roles";
import { ui } from "../../stores/ui.svelte";
import RolesPanel from "./RolesPanel.svelte";

const first = { instance_id: "one", model: "alpha" };
const second = { instance_id: "two", model: "beta" };
function serve() {
  let entries = [first, second];
  let revision = 1;
  let failure: string | null = null;
  let readError = false;
  const saved: string[][] = [];
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "provider_account_list") return { accounts: [first, second].map(e => ({ instance_id: e.instance_id, vendor: "demo", models: [e.model] })) };
    if (op.op === "roles_get") {
      if (readError) throw new Error("Read unavailable");
      return { revision, roles: ROLE_IDS.map(id => ({ id, saved: true, routing_roles: [], entries: id === "orchestrator" ? entries : [first] })),
        suggested: [first], needs_ranking: false };
    }
    if (op.op === "roles_set") {
      if (failure) throw failure;
      if (op.expected_revision !== revision) throw new Error("Revision conflict");
      const row = op.roles.find(r => r.role === "orchestrator");
      if (!row) throw new Error("Missing orchestrator order");
      entries = row.entries;
      saved.push(entries.map(e => e.instance_id));
      revision++;
      return { revision };
    }
    throw new Error("Unexpected operation");
  });
  return { change: () => { entries = [second]; revision++; }, fail: (value: string | null) => { failure = value; },
    readError: (value: boolean) => { readError = value; }, saved };
}
const rows = () => within(screen.getByTestId("role-orchestrator")).getAllByTestId("role-entry");
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("drags a role entry, persists the changed order, and reloads the confirmed revision", async () => {
  const server = serve();
  render(RolesPanel);
  await screen.findByTestId("role-orchestrator");
  const [one, two] = rows();
  await fireEvent.dragStart(two!);
  await fireEvent.dragOver(one!);
  await fireEvent.drop(one!);
  await fireEvent.dragEnd(two!);
  expect(rows()[0]).toHaveAccessibleName(/beta/);
  await fireEvent.click(screen.getByTestId("roles-save"));
  expect(server.saved).toEqual([["two", "one"]]);
  await waitFor(() => expect(screen.getByTestId("roles-save")).toBeDisabled());
});

it("prevents saving an empty fallback order, refocuses Add and restores discarded entries", async () => {
  const server = serve();
  render(RolesPanel);
  await fireEvent.click(await screen.findByTestId("role-orchestrator-remove-0"));
  await fireEvent.click(screen.getByTestId("role-orchestrator-remove-0"));
  expect(screen.getByTestId("role-orchestrator-add")).toHaveFocus();
  await fireEvent.click(screen.getByTestId("roles-save"));
  expect(await screen.findByRole("alert")).toBeInTheDocument();
  expect(server.saved).toEqual([]);
  await fireEvent.click(screen.getByTestId("roles-discard"));
  expect(rows()).toHaveLength(2);
  expect(screen.getByTestId("roles-save")).toBeDisabled();
});

it("keeps a dirty draft across external changes, then reloads the winning order on conflict", async () => {
  const server = serve();
  render(RolesPanel);
  await fireEvent.click(await screen.findByTestId("role-orchestrator-down-0"));
  server.change();
  ui.rolesRevision++;
  expect(rows()).toHaveLength(2);
  await fireEvent.click(screen.getByTestId("roles-save"));
  expect(await screen.findByRole("alert")).toHaveTextContent(/changed/i);
  expect(rows()).toHaveLength(1);
  expect(rows()[0]).toHaveAccessibleName(/beta/);
  expect(server.saved).toEqual([]);
});

it("retries a failed read and a refused save without losing the draft", async () => {
  const server = serve();
  server.readError(true);
  render(RolesPanel);
  expect(await screen.findByRole("alert")).toHaveTextContent("Read unavailable");
  server.readError(false);
  await fireEvent.click(screen.getByTestId("roles-retry"));
  await fireEvent.click(await screen.findByTestId("role-orchestrator-up-1"));
  server.fail("Write refused");
  await fireEvent.click(screen.getByTestId("roles-save"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Write refused");
  expect(rows()[0]).toHaveAccessibleName(/beta/);
  server.fail(null);
  await fireEvent.click(screen.getByTestId("roles-save"));
  expect(server.saved).toEqual([["two", "one"]]);
});
