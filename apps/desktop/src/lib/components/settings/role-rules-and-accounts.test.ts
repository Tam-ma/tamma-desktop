import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { SettingsEntry } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import RolesPanel from "./RolesPanel.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });
function serve(accounts = true) {
  let revision = 2;
  let entries: SettingsEntry[] = [{ instance_id: "first", model: "small" }];
  let rules = { allow: ["legacy", "keep"], deny: ["retired"] };
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "provider_account_list") return { accounts: accounts ? [
      { instance_id: "first", vendor: "vendor", models: ["small"] },
      { instance_id: "backup", vendor: "other", billing: "subscription", default_model: "model", models: ["model"] },
    ] : [] };
    if (op.op === "roles_get") return { revision, roles: [{ id: "orchestrator", saved: true, rules, entries }] };
    if (op.op === "roles_set") {
      if (op.expected_revision !== revision || op.roles.length !== 1 || op.roles[0]?.role !== "orchestrator") throw new Error("Wrong role write");
      entries = op.roles[0].entries;
      rules = op.roles[0].rules ?? rules;
      return { revision: ++revision };
    }
    throw new Error("Unexpected operation");
  });
  return { read: () => ({ revision, entries, rules }) };
}

it("removes and adds allow and deny rules without rewriting the ranking", async () => {
  const host = serve();
  render(RolesPanel);
  const edit = await screen.findByTestId("role-orchestrator-edit-rules");
  await fireEvent.click(edit);
  for (const [kind, old, next] of [["allow", "legacy", "other/model"], ["deny", "retired", "vendor"]]) {
    await fireEvent.click(screen.getByTestId("role-orchestrator-" + kind + "-remove-" + old));
    await fireEvent.change(screen.getByTestId("role-orchestrator-" + kind + "-add"), { target: { value: next } });
  }
  await fireEvent.click(edit);
  expect(screen.queryByTestId("role-orchestrator-rules-editor")).toBeNull();
  await fireEvent.click(screen.getByTestId("roles-save"));
  await waitFor(() => expect(screen.getByTestId("roles-save")).toBeDisabled());
  expect(host.read()).toEqual({ revision: 3, entries: [{ instance_id: "first", model: "small" }],
    rules: { allow: ["keep", "other/model"], deny: ["vendor"] } });
  expect(screen.getByTestId("role-orchestrator-rules")).toHaveTextContent("other/model");
});

it("offers the subscription default and saves it as a separate account fallback", async () => {
  const host = serve();
  render(RolesPanel);
  const add = await screen.findByTestId("role-orchestrator-add");
  await fireEvent.click(add);
  await fireEvent.change(screen.getByTestId("role-orchestrator-add-account"), { target: { value: "backup" } });
  const picker = screen.getByTestId("role-orchestrator-add-model");
  expect(within(picker).getAllByRole("option").map(o => (o as HTMLOptionElement).value)).toEqual(["", "m:", "m:model"]);
  await fireEvent.change(picker, { target: { value: "m:" } });
  expect(screen.getByTestId("role-orchestrator-add")).toHaveFocus();
  await fireEvent.click(screen.getByTestId("roles-save"));
  await waitFor(() => expect(screen.getByTestId("roles-save")).toBeDisabled());
  expect(host.read().entries).toEqual([{ instance_id: "first", model: "small" }, { instance_id: "backup", model: "" }]);
});

it("cancels account selection without creating a draft change", async () => {
  serve();
  render(RolesPanel);
  const add = await screen.findByTestId("role-orchestrator-add");
  await fireEvent.click(add);
  await fireEvent.click(screen.getByTestId("role-orchestrator-add-cancel"));
  expect(screen.getByTestId("role-orchestrator-add")).toHaveFocus();
  expect(screen.queryByTestId("role-orchestrator-add-account")).toBeNull();
  expect(screen.getByTestId("roles-save")).toBeDisabled();
});

it("keeps a saved ranking visible when no configured account is currently available", async () => {
  serve(false);
  render(RolesPanel);
  expect(await screen.findByTestId("role-orchestrator")).toHaveTextContent("first");
  expect(screen.queryByTestId("role-orchestrator-add")).toBeNull();
  expect(screen.getByText(/No accounts are signed in yet/)).toBeVisible();
});
