import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { usage } from "../../stores/usage.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import AccountLimits from "./AccountLimits.svelte";
import TryAgainButton from "./TryAgainButton.svelte";

afterEach(() => { cleanup(); usage.reset(); vi.restoreAllMocks(); });

it.each([{}, null, { status: "unrecognized" }])("shows a failed retry and allows another attempt after an unrecognized reply", async reply => {
  let attempts = 0;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host command");
    if (args.op.op === "quota_snapshot") return { accounts: [] };
    if (args.op.op === "limits_try_again" && args.op.instance_id === "docs") return ++attempts === 1 ? reply : { status: "back" };
    throw new Error("Unexpected account");
  });
  render(TryAgainButton, { id: "docs", label: "Documentation" });
  const retry = screen.getByRole("button", { name: /Documentation/ });
  await fireEvent.click(retry);
  expect(await screen.findByRole("status")).toHaveTextContent(i18n.t("limits.triedFailed"));
  await waitFor(() => expect(retry).toBeEnabled());
  await fireEvent.click(retry);
  expect(screen.getByRole("status")).toHaveTextContent(i18n.t("limits.triedBack"));
});

it("shows the provider's last failure, then the new read failure, until a successful check replaces both", async () => {
  usage.snapshot = normalizeQuotaSnapshot({ accounts: [{ instance_id: "docs", unavailable: { message: "Old provider failure" } }] });
  vi.spyOn(daemon, "request").mockRejectedValueOnce("Probe offline").mockResolvedValueOnce({ account: { instance_id: "docs", checked_at_ms: 60000 } });
  render(AccountLimits, { id: "docs" });
  const check = screen.getByTestId("account-check-docs");
  expect(screen.getByRole("status")).toHaveTextContent("Old provider failure");
  await fireEvent.click(check);
  expect(screen.getByRole("status")).toHaveTextContent(i18n.t("limits.readFailed"));
  await fireEvent.click(check);
  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByText(i18n.t("limits.checked", { time: new Date(60000).toLocaleString() }))).toBeVisible();
});
