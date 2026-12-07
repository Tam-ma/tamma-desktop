import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import RolesPanel from "./RolesPanel.svelte";
import RolesPrompt from "./RolesPrompt.svelte";

afterEach(() => { cleanup(); rolesPrompt.dismiss(); vi.restoreAllMocks(); });
it("keeps a saved model that is absent from today's catalog visible alongside its older-order notice", async () => {
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "roles_get") return { revision: 2, roles: [{ id: "chat", saved: true, older_orders: ["old-order"], entries: [{ instance_id: "docs", model: "legacy-model" }] }] };
    if (op.op === "provider_account_list") return { accounts: [{ instance_id: "docs", account: "Docs", models: ["new-model"], billing: "subscription" }] };
    return {};
  });
  render(RolesPanel);
  expect(await screen.findByTestId("role-chat-older")).toHaveTextContent(i18n.t("roles.older"));
  expect(screen.getAllByRole("option", { name: /legacy-model/ }).length).toBeGreaterThan(0);
});

it("offers manual role setup when the daemon requires a ranking but proposes no models", async () => {
  vi.spyOn(daemon, "call").mockImplementation(async op => op.op === "roles_get" ? { needs_ranking: true, roles: [], suggested: [] } : {});
  render(RolesPrompt);
  const mayStart = rolesPrompt.ensure("docs");
  expect(await screen.findByText(i18n.t("roles.prompt.noSuggestion"))).toBeVisible();
  expect(screen.queryByTestId("roles-prompt-use-suggested")).toBeNull();
  await fireEvent.click(screen.getByTestId("roles-prompt-choose"));
  await expect(mayStart).resolves.toBe(false);
});

it("shows an unknown price for a suggested model missing from a known subscription account in both role surfaces", async () => {
  const legacy = { instance_id: "docs", model: "archived" };
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "roles_get") return { needs_ranking: true, roles: [{ id: "chat", saved: false, entries: [] }], suggested: [legacy] };
    if (op.op === "provider_account_list") return { accounts: [{ instance_id: "docs", driver: "codex",
      account: "Docs", billing: "subscription", models: ["new"], model_prices: { new: { input: 1, output: 5 } } }] };
    throw new Error("Unexpected read");
  });
  render(RolesPanel);
  const suggestion = await screen.findByTestId("role-chat-suggestion");
  expect(suggestion.querySelector("[title]")).toHaveAttribute("title", i18n.t("cost.unknown"));
  render(RolesPrompt);
  const starting = rolesPrompt.ensure("docs");
  const prompt = await screen.findByTestId("roles-prompt-role-chat");
  expect(prompt).toHaveTextContent("archived");
  expect(prompt.querySelector("[title]")).toHaveAttribute("title", i18n.t("cost.unknown"));
  await fireEvent.click(screen.getByTestId("roles-prompt-choose"));
  await expect(starting).resolves.toBe(false);
});
