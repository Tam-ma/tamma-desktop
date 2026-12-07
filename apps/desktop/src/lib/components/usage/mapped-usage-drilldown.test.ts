import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { usage } from "../../stores/usage.svelte";
import { ui } from "../../stores/ui.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import UsageTab from "./UsageTab.svelte";
import AccountLimits from "./AccountLimits.svelte";
import ProviderSetup from "./ProviderSetup.svelte";

afterEach(() => { cleanup(); usage.reset(); usage.overrides = {}; localStorage.clear(); vi.restoreAllMocks(); });

it("opens the destination model with both source aliases and returns to its breakdown row", async () => {
  const now = Date.UTC(2026, 0, 1, 12);
  ui.usageRange = "24h";
  ui.usageEnv = "all";
  usage.overrides = {};
  daemon.state.usage = ["custom-a", "custom-b"].map((model, i) => ({
    at: now, id: String(i), account: "work", provider: "codex", model, environment: "local", session: "one", speed: "standard",
    input: 15, output: 5, cacheRead: 0, cacheWrite: 0, reportedUsd: null,
  }));
  vi.spyOn(daemon, "request").mockResolvedValue({});
  for (const model of ["custom-a", "custom-b"]) usage.setOverride(model, { mapTo: "team-default" });
  render(UsageTab, { now });
  const row = screen.getByTestId("model-row");
  expect(row).toHaveTextContent("+2 mapped");
  await fireEvent.click(screen.getByRole("button", { name: "Open team-default details" }));
  expect(await screen.findByTestId("model-drawer")).toHaveTextContent("Includes custom-a, custom-b (mapped)");
  await fireEvent.click(screen.getByRole("button", { name: "Close model details" }));
  await waitFor(() => expect(screen.queryByTestId("model-drawer")).toBeNull());
  expect(screen.getByTestId("model-row")).toHaveTextContent("team-default");
});

it.each(["agy_sign_in_unconfirmed", "multiline_through_batch_shim", "other"] as const)("shows the account restriction for %s above the previous probe message", code => {
  usage.snapshot = normalizeQuotaSnapshot({ accounts: [{ instance_id: "docs", unavailable: { reason: "cannot_run", code, message: "Previous result" } }] });
  render(AccountLimits, { id: "docs" });
  expect(screen.getByTestId("limits-cannot-run")).toHaveTextContent(i18n.t(`provider.cannotRun.${code}`));
  expect(screen.queryByText("Previous result")).toBeNull();
});

it("can reopen the verification page when the automatic browser handoff fails", async () => {
  const urls: string[] = [];
  const url = "https://example.test/sign-in";
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command === "open_external" && "url" in args) {
      urls.push(String(args.url));
      if (urls.length === 1) throw new Error("Unavailable");
      return null;
    }
    if ("op" in args && args.op.op === "provider_login_start") return { login: {
      login_id: "docs-login", instance_id: "docs", status: "pending", awaiting_code: true, verification_uri: url,
    } };
    throw new Error("Unexpected request");
  });
  render(ProviderSetup, { instanceId: "docs", initialLogin: true, pollMs: 60000 });
  expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("external.failed"));
  await fireEvent.click(screen.getByTestId("login-open-google"));
  expect(urls).toEqual([url, url]);
  expect(screen.getByTestId("login-code-input")).toBeVisible();
});
