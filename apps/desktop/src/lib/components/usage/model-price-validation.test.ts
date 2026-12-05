import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { usage } from "../../stores/usage.svelte";
import { modelBreakdown, type UsageRecord } from "../../usage/model";
import ModelDrawer from "./ModelDrawer.svelte";

const record: UsageRecord = { model: "offline-model", at: 1, id: "turn", account: "local", provider: "test", environment: "local",
  session: "one", speed: "standard", input: 1_000_000, output: 0, cacheRead: 0, cacheWrite: 0, reportedUsd: null };

function open() {
  const row = modelBreakdown([record], usage.overrides)[0]!;
  return render(ModelDrawer, { row, records: [record], range: "24h", now: 1, onClose: vi.fn() });
}
beforeEach(() => { usage.overrides = {}; });
afterEach(() => { cleanup(); usage.resetOverride(record.model); });

it.each([
  ["Map to model id", "invalid model", "Map to must be a model id"],
  ["Map to model id", record.model, "A model cannot map to itself"],
  ["Input USD per 1M", "-0.1", "Input rate must be a number"],
  ["Input USD per 1M", "Infinity", "Input rate must be a number"],
])("does not publish a price after entering %s = %s", async (field, value, error) => {
  open();
  await fireEvent.input(screen.getByLabelText(field), { target: { value } });
  await fireEvent.submit(screen.getByRole("form"));
  expect(screen.getByRole("alert")).toHaveTextContent(error);
  expect(modelBreakdown([record], usage.overrides)[0]?.source).toBe("unpriced");
});

it("reads saved prices into the editor and removes their effect from the next cost breakdown on reset", async () => {
  usage.setOverride(record.model, { inputPerM: 4, outputPerM: 0 });
  open();
  expect(screen.getByLabelText("Input USD per 1M")).toHaveValue("4");
  expect(modelBreakdown([record], usage.overrides)[0]?.cost).toBe(4);
  await fireEvent.click(screen.getByRole("button", { name: "Reset to automatic" }));
  expect(screen.getByRole("button", { name: "Reset to automatic" })).toBeDisabled();
  expect(modelBreakdown([record], usage.overrides)[0]?.source).toBe("unpriced");
});
