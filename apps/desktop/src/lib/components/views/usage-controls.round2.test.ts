import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { usage } from "../../stores/usage.svelte";
import { ui } from "../../stores/ui.svelte";
import UsageLimits from "./UsageLimits.svelte";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});
it("refreshes limits manually, updates the last-check label and preserves editable-field keystrokes", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-01-05T12:00:00Z"));
  vi.spyOn(usage, "refresh").mockResolvedValue(undefined);
  const check = vi.spyOn(usage, "checkAll").mockImplementation(async () => {
    usage.checkedAt = Date.now();
  });
  usage.loading = false;
  usage.checkedAt = null;
  ui.usageTab = "usage";
  render(UsageLimits);
  expect(screen.getByTestId("checked-at")).toHaveTextContent("Not checked yet");
  await fireEvent.click(screen.getByLabelText("Refresh usage and limits"));
  expect(check).toHaveBeenCalledWith({ manual: true });
  expect(screen.getByTestId("checked-at")).toHaveTextContent(/just now/i);
  await vi.advanceTimersByTimeAsync(120000);
  expect(screen.getByTestId("checked-at")).not.toHaveTextContent(/just now/i);
  const environment = screen.getByLabelText("Environment");
  await fireEvent.keyDown(environment, { key: "l" });
  expect(ui.usageTab).toBe("usage");
  await fireEvent.click(screen.getByRole("tab", { name: /Limits/ }));
  expect(screen.getByTestId("limits-tab")).toBeVisible();
  await fireEvent.click(screen.getByRole("tab", { name: /Usage/ }));
  expect(screen.getByLabelText("Environment")).toBeVisible();
});

it("keeps the limits tab usable when a refresh reports an error", async () => {
  vi.spyOn(usage, "refresh").mockResolvedValue(undefined);
  vi.spyOn(usage, "checkAll").mockImplementation(async () => {
    usage.error = "Meter unavailable";
  });
  usage.error = null;
  usage.loading = false;
  ui.usageTab = "limits";
  try {
    render(UsageLimits);
    await fireEvent.click(screen.getByLabelText("Refresh usage and limits"));
    expect(screen.getByText(/Limits check failed: Meter unavailable/)).toBeVisible();
    expect(screen.getByTestId("limits-tab")).toBeVisible();
  } finally {
    usage.error = null;
  }
});
