import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import type { ComponentProps } from "svelte";
import { afterEach, expect, it } from "vitest";
import Icon, { ICONS, type IconName } from "./Icon.svelte";
import Meter from "./Meter.svelte";
import StatusDot from "./StatusDot.svelte";
import Toggle from "./Toggle.svelte";

afterEach(cleanup);

it("renders every catalog icon with visible geometry and exposes titles only when supplied", async () => {
  const view = render(Icon, { props: { name: "orc" } });
  expect(screen.queryByRole("img")).toBeNull();
  for (const name of Object.keys(ICONS) as IconName[]) {
    await view.rerender({ name, title: name });
    const icon = screen.getByRole("img", { name });
    expect(icon.querySelectorAll("path, rect, circle").length, name).toBeGreaterThan(0);
  }
  await view.rerender({ name: "sbLeft", filled: true });
  expect(view.container.querySelector("path[fill='currentColor']")).toBeInTheDocument();
  await view.rerender({ name: "sbLeft", filled: false });
  expect(view.container.querySelector("path[fill='currentColor']")).toBeNull();
});

it.each([
  [0, "bg-fg"], [89, "bg-fg"], [90, "bg-warn"], [94, "bg-warn"], [95, "bg-danger"], [100, "bg-danger"],
] as const)("draws a %i%% meter with matching numeric value and warning level", (pct, tone) => {
  render(Meter, { props: { label: "Plan", pct } });
  const meter = screen.getByRole("meter", { name: "Plan" });
  expect(meter).toHaveAttribute("aria-valuenow", String(pct));
  expect(meter.firstElementChild).toHaveClass(tone);
  expect(meter.firstElementChild).toHaveStyle({ width: pct + "%" });
  expect(screen.getByText(pct + "%")).toBeVisible();
});

it("removes the numeric reading when the provider stops reporting usage", async () => {
  const view = render(Meter, { props: { label: "Live", pct: 0 } });
  await view.rerender({ pct: null, detail: "Provider offline" });
  expect(screen.getByRole("meter")).not.toHaveAttribute("aria-valuenow");
  expect(screen.getByRole("meter")).toHaveAttribute("aria-valuetext", "unknown");
  expect(screen.getByText("Provider offline")).toBeVisible();
});

const colors = {
  running: "bg-ok", waiting: "bg-warn", error: "bg-danger", idle: "bg-dim", done: "bg-accent",
} satisfies Record<ComponentProps<typeof StatusDot>["tone"], string>;

it.each(Object.keys(colors) as (keyof typeof colors)[])("uses the %s state color alongside its accessible label", (tone) => {
  render(StatusDot, { props: { tone, label: tone } });
  expect(screen.getByRole("img", { name: tone })).toHaveClass(colors[tone]);
});

it("requests the inverse checked state, links its hint via aria-describedby, and leaves a disabled switch alone", async () => {
  const submitted: boolean[] = [];
  const view = render(Toggle, { props: {
    checked: false, label: "Auto open", hint: "Show decisions", testId: "auto", onchange: (next) => submitted.push(next),
  } });
  const control = screen.getByRole("switch", { name: "Auto open" });
  const hint = screen.getByText("Show decisions");
  expect(hint).toBeVisible();
  expect(control).toHaveAttribute("aria-describedby", hint.id);
  expect(control).toHaveAccessibleDescription("Show decisions");
  await fireEvent.click(control);
  expect(submitted).toEqual([true]);
  expect(control).not.toBeChecked();
  await view.rerender({ checked: true });
  expect(control).toBeChecked();
  await fireEvent.click(control);
  await view.rerender({ disabled: true, hint: undefined });
  expect(control).not.toHaveAttribute("aria-describedby");
  control.click();
  expect(submitted).toEqual([true, false]);
});
