import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import LimitBar from "../usage/LimitBar.svelte";

const local = (y: number, mo: number, d: number, h: number, mi: number) => new Date(y, mo - 1, d, h, mi).getTime();
const NOW = local(2026, 12, 1, 9, 0);

afterEach(cleanup);

describe("an account's limit bar", () => {
  it("shows the bar and when it resets", () => {
    render(LimitBar, { limit: { state: "ok", usedPct: 41.6, window: "weekly", resetsAt: local(2026, 12, 3, 23, 39), source: "exact", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-bar")).toHaveAttribute("data-state", "ok");
    expect(screen.getByTestId("limit-bar-fill")).toHaveStyle({ width: "42%" });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("42% used · resets Thu 23:39");
    expect(screen.getByText("Weekly")).toBeInTheDocument();
    expect(screen.queryByTestId("limit-badge-near")).toBeNull();
  });

  it("warns when nearly used up", () => {
    render(LimitBar, { limit: { state: "near", usedPct: 93, window: "5h", resetsAt: local(2026, 12, 1, 23, 39), source: "exact", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-badge-near")).toHaveTextContent("Nearly used up");
    expect(screen.getByTestId("limit-text")).toHaveTextContent("93% used · resets Tue 23:39");
  });

  it("says Out until <date time> when used up, and marks an estimated time", () => {
    render(LimitBar, { limit: { state: "out", usedPct: 100, window: "monthly", resetsAt: local(2026, 12, 9, 23, 39), source: "estimated", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-badge-out")).toHaveTextContent("Out");
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Out until Wed 9 Dec 23:39 · estimated");
    expect(screen.getByTestId("limit-bar-fill")).toHaveStyle({ width: "100%" });
  });

  it("says plainly when the reset time or the usage is unknown", () => {
    const { unmount } = render(LimitBar, { limit: { state: "out", usedPct: 100, window: null, resetsAt: null, source: "unknown", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Out of usage · reset time unknown");
    unmount();
    const cant = render(LimitBar, { limit: { state: "out", usedPct: 100, window: null, resetsAt: null, source: "unknown", checkedAt: NOW, stale: false, canAutoCheck: false }, now: NOW });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Can't tell us when it's back. Press Try again, or check the account.");
    cant.unmount();
    render(LimitBar, { limit: null, now: NOW });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Usage unknown");
    expect(screen.getByText("This account hasn't reported its usage yet")).toBeInTheDocument();
    expect(screen.queryByTestId("limit-bar-fill")).toBeNull();
  });
});

describe("the limits of an account that can't run", () => {
  it("say why instead of asking to sign in", async () => {
    const { usage } = await import("../../stores/usage.svelte");
    const { normalizeQuotaSnapshot } = await import("../../usage/limits");
    const AccountLimits = (await import("../usage/AccountLimits.svelte")).default;
    usage.snapshot = normalizeQuotaSnapshot({ accounts: [{ instance_id: "agy", status: "cannot_run", check_enabled: true, unavailable: { reason: "cannot_run", code: "agy_shared_sign_in" } }] });
    render(AccountLimits, { id: "agy" });
    expect(screen.getByTestId("limits-cannot-run")).toHaveTextContent("Switch this account to the normal sign-in");
    expect(screen.queryByText("Sign in to check limits")).toBeNull();
    usage.snapshot = null;
  });
});

describe("Try again on an account that can't tell when it's back", () => {
  it("replaces Check now on the account card and asks the account once", async () => {
    const { usage } = await import("../../stores/usage.svelte");
    const { normalizeQuotaSnapshot } = await import("../../usage/limits");
    const AccountLimits = (await import("../usage/AccountLimits.svelte")).default;
    usage.snapshot = normalizeQuotaSnapshot({ accounts: [{ instance_id: "pi", probe_supported: false, check_enabled: true, limits: { state: "out", can_auto_check: false } }] });
    const tryAgain = vi.spyOn(usage, "tryAgain").mockResolvedValue("back");
    render(AccountLimits, { id: "pi" });
    const button = screen.getByTestId("try-again");
    expect(button).toHaveTextContent("Try again");
    await fireEvent.click(button);
    expect(tryAgain).toHaveBeenCalledWith("pi");
    expect(tryAgain).toHaveBeenCalledTimes(1);
    usage.snapshot = null;
    tryAgain.mockRestore();
  });
});

describe("the Try again button says what it found", () => {
  it("shows every outcome next to the button", async () => {
    const { usage } = await import("../../stores/usage.svelte");
    const TryAgainButton = (await import("../usage/TryAgainButton.svelte")).default;
    const cases: [string, string][] = [
      ["back", "Available again"],
      ["still_out", "Still out of usage"],
      ["too_soon", "Try again in a minute"],
      ["failed", "Couldn't reach the account. Try again later."],
      ["resumed_work", "Trying again with your waiting work."],
      ["next_task", "We'll use Pi Work again for the next task."],
    ];
    for (const [status, text] of cases) {
      const spy = vi.spyOn(usage, "tryAgain").mockImplementation(async (id: string) => {
        usage.tried[id] = status as never;
        return status as never;
      });
      const view = render(TryAgainButton, { id: "pi", label: "Pi Work" });
      await fireEvent.click(screen.getByTestId("try-again"));
      expect(await screen.findByTestId("try-again-result")).toHaveTextContent(text);
      view.unmount();
      spy.mockRestore();
      delete usage.tried["pi"];
    }
  });
});
