import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
import { ui } from "../../stores/ui.svelte";
import RolesPrompt from "./RolesPrompt.svelte";

afterEach(() => { cleanup(); rolesPrompt.dismiss(); vi.restoreAllMocks(); });

it("keeps the run paused after a refused suggested ranking and allows choosing the roles in Settings", async () => {
  const entry = { instance_id: "work", model: "small" };
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    switch (op.op) {
      case "roles_get": return { revision: 2, needs_ranking: true, roles: [{ id: "developer", entries: [entry] }],
        suggested_by_role: { developer: { specific: true, label: "Other model", entries: [{ ...entry, model: "other" }] } } };
      case "provider_account_list": throw new Error("Accounts unavailable");
      case "roles_set": throw new Error("Routing revision changed");
      default: return {};
    }
  });
  render(RolesPrompt);
  const mayStart = rolesPrompt.ensure("project");
  const row = await screen.findByTestId("roles-prompt-role-developer");
  expect(row).toHaveTextContent("small");
  expect(row).not.toHaveTextContent("Other model");
  await fireEvent.click(screen.getByTestId("roles-prompt-use-suggested"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Routing revision changed");
  await fireEvent.click(screen.getByTestId("roles-prompt-choose"));
  await expect(mayStart).resolves.toBe(false);
  expect([ui.settingsSection, ui.settingsPage]).toEqual(["ai-accounts", "roles"]);
});

it("keeps a run paused when the roles could not be read and the prompt is dismissed", async () => {
  vi.spyOn(daemon, "call").mockRejectedValue(new Error("Roles offline"));
  render(RolesPrompt);
  const mayStart = rolesPrompt.ensure();
  expect(await screen.findByRole("alert")).toHaveTextContent("Roles offline");
  expect(screen.queryByTestId("roles-prompt-use-suggested")).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: "Not now" }));
  await expect(mayStart).resolves.toBe(false);
});
