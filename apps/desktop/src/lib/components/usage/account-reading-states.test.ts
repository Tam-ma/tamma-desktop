import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { usage } from "../../stores/usage.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import AccountLimits from "./AccountLimits.svelte";
import AccountDrawer from "./AccountDrawer.svelte";
import LimitsSnapshot from "./LimitsSnapshot.svelte";

const now = Date.UTC(2026, 4, 1, 12);
const account = (extra: Record<string, unknown>) => normalizeQuotaSnapshot({ accounts: [{
  instance_id: "work", projection: { provider: "codex", account: "Office" }, ...extra,
}] })[0]!;

afterEach(() => { cleanup(); usage.reset(); vi.restoreAllMocks(); });

it.each([
  ["active_until", "exact", "limits.activeUntil"],
  ["renews", "estimated", "limits.renewsEstimated"],
  ["renews", "exact", "limits.renews"],
] as const)("shows the confirmed %s / %s renewal alongside quota", (kind, source, key) => {
  usage.snapshot = [account({ renewal: { at_ms: now, kind, source }, windows: [
    { id: "weekly", label: "Weekly", used_percent: 40 },
    { id: "daily", kind: "daily", group: { name: "Team" }, used_percent: 92 },
    { id: "unknown", kind: "weekly", group: { name: "New" } },
  ] })];
  render(AccountLimits, { id: "work" });
  expect(screen.getByTestId("plan-renewal")).toHaveTextContent(i18n.t(key, { date: new Date(now).toLocaleDateString() }));
  expect(screen.getByText(/Weekly · 60% left/)).toBeVisible();
  expect(within(screen.getByRole("region", { name: "Team" })).getByRole("meter")).toHaveAttribute("aria-valuenow", "8");
  expect(within(screen.getByRole("region", { name: "New" })).queryByRole("meter")).toBeNull();
});

it("distinguishes a lapsed login from a failed quota check and an ongoing check", async () => {
  usage.snapshot = [account({ stale: true, stale_reason: "sign_in_lapsed", unavailable: { message: "old error" } })];
  render(AccountLimits, { id: "work" });
  expect(screen.getByTestId("limits-stale-lapsed")).toBeVisible();
  expect(screen.queryByText("old error")).toBeNull();
  usage.checking["work"] = true;
  usage.failures["work"] = 1;
  await tick();
  expect(screen.getByRole("button", { name: i18n.t("limits.checking") })).toBeDisabled();
  expect(screen.getByText(i18n.t("limits.readFailed"))).toBeVisible();
});

it("shows loading, read failure and recent confirmation distinctly in the cached snapshot", async () => {
  vi.spyOn(usage, "refresh").mockResolvedValue(undefined);
  usage.snapshot = [];
  render(LimitsSnapshot);
  expect(screen.getByText("Not checked yet")).toBeVisible();
  expect(screen.getByText(/No provider accounts/)).toBeVisible();
  usage.loading = true;
  await tick();
  expect(screen.getByText(/Checking limits/)).toBeVisible();
  usage.loading = false;
  usage.error = "Quota unavailable";
  usage.checkedAt = Date.now();
  await tick();
  expect(screen.getByText(/Checked just now/)).toBeVisible();
  expect(screen.getByText(/Quota unavailable/)).toBeVisible();
});

it.each([new Error("Credit expired"), "Credit expired"])("leaves reset credits available after a refused redemption", async reason => {
  vi.spyOn(daemon, "request").mockResolvedValue({});
  vi.spyOn(usage, "redeem").mockRejectedValue(reason);
  const close = vi.fn();
  const view = render(AccountDrawer, { account: account({ stale: true, windows: [{ id: "today" }],
    reset_credits: [{ id: "once", label: "Holiday credit", expires_at_ms: now + 300_000 }] }), now, onClose: close });
  expect(screen.getByText(/Holiday credit · expires in/)).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: "Use reset" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Credit expired");
  expect(screen.getByRole("button", { name: "Use reset" })).toBeEnabled();
  await view.rerender({ account: account({}), now, onClose: close });
  expect(screen.getByText("No banked resets on this account.")).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: "Close account details" }));
  expect(close).toHaveBeenCalledOnce();
});

it.each([["unsupported", "limits.unsupported"], ["auth_required", "limits.auth"]] as const)(
  "explains a %s quota response without presenting a stale percentage", (reason, label) => {
    usage.snapshot = [account({ unavailable: { reason } })];
    render(AccountLimits, { id: "work" });
    expect(screen.getByText(i18n.t(label))).toBeVisible();
    expect(screen.queryByRole("meter")).toBeNull();
    expect(screen.getByTestId("account-check-work")).toBeVisible();
  },
);

it("drops a reset error once the drawer is closed from code, so the same account reopens without it", async () => {
  const work = account({ reset_credits: [{ id: "credit", label: "Work credit" }] });
  vi.spyOn(usage, "redeem").mockRejectedValue(new Error("Credit expired"));
  const view = render(AccountDrawer, { account: work, now, onClose: () => {} });
  await fireEvent.click(screen.getByRole("button", { name: "Use reset" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Credit expired");
  await view.rerender({ account: null, now, onClose: () => {} });
  await view.rerender({ account: work, now, onClose: () => {} });
  expect(screen.getByText("Work credit")).toBeVisible();
  expect(screen.queryByText("Credit expired")).toBeNull();
});

it("ignores a reset that fails after its drawer was closed and reopened, and keeps busy to its own showing", async () => {
  const work = account({ reset_credits: [{ id: "credit", label: "Work credit" }] });
  let fail!: (error: Error) => void;
  vi.spyOn(usage, "redeem").mockImplementation(() => new Promise((_, reject) => { fail = reject; }));
  const view = render(AccountDrawer, { account: work, now, onClose: () => {} });
  await fireEvent.click(screen.getByRole("button", { name: "Use reset" }));
  expect(screen.getByRole("button", { name: "Using…" })).toBeDisabled();
  await view.rerender({ account: null, now, onClose: () => {} });
  await view.rerender({ account: work, now, onClose: () => {} });
  expect(screen.getByRole("button", { name: "Use reset" })).toBeEnabled();
  fail(new Error("Credit expired"));
  await new Promise(resolve => setTimeout(resolve, 0));
  await tick();
  expect(screen.queryByText("Credit expired")).toBeNull();
  expect(screen.getByRole("button", { name: "Use reset" })).toBeEnabled();
});
