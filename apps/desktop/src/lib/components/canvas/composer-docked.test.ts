// Both message boxes are docked to the bottom of their pane, edge to edge under one top
// divider: no side or bottom gutter, no outer radius, side border or floating shadow.
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import type { SubThread } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import SubThreadView from "../dock/SubThreadView.svelte";
import Composer from "./Composer.svelte";

const FLOATING = /\b(rounded-\S+|shadow-\S+|border-[xlrbse]|border(?=\s|$)|p[xb]-\S+|m[xb]-\S+)/;

function classes(el: Element): string[] {
  return el.className.split(/\s+/).filter(Boolean);
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.chatSessions = {};
  ui.setDraft("repo", "");
  ui.usageCard = false;
  tammaAi.status = null;
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.usageCard = false;
});

describe("the main message box", () => {
  it("spans the pane edge to edge, docked under a top divider, with padding only inside", () => {
    render(Composer);
    const form = screen.getByRole("form");
    const box = screen.getByTestId("composer-box");
    // Nothing around the box: the form adds no gutter, gap or background of its own.
    expect(form.className).not.toMatch(FLOATING);
    expect(form.className).not.toMatch(/\bbg-/);
    expect(box.parentElement).toBe(form);
    // The box: full width, one top divider on the surface colour, no radius, side border or shadow.
    const c = classes(box);
    expect(c).toEqual(expect.arrayContaining(["w-full", "border-t", "border-line", "bg-surface"]));
    expect(c.some((k) => /^rounded/.test(k) || /^shadow/.test(k) || /^border-[xlrbse]$/.test(k) || k === "border")).toBe(false);
    expect(c.some((k) => /^(m[xytb]?|pb|pt|py)-/.test(k))).toBe(false);
    // The divider takes the accent while typing.
    expect(c).toContain("focus-within:border-t-accent");
    // The text and the toolbar keep their own inner padding.
    expect(screen.getByTestId("composer-input").className).toMatch(/\bpx-3\b.*\bpt-3\b/);
    expect(screen.getByTestId("composer-send").closest("div")?.className).toMatch(/\bpb-2\b/);
  });

  it("opens the command menu above the divider, on the pane's gutters, without moving the box", async () => {
    render(Composer);
    await fireEvent.click(screen.getByTestId("composer-commands"));
    const menu = screen.getByTestId("slash-menu");
    expect(menu.parentElement).toBe(screen.getByTestId("composer-box"));
    expect(classes(menu)).toEqual(expect.arrayContaining(["absolute", "bottom-full", "inset-x-6", "mb-2"]));
  });

  it("puts the usage card above the box, on the gutters, and the box stays the form's last child", async () => {
    render(Composer);
    expect(screen.queryByTestId("composer-notices")).toBeNull();
    const box = screen.getByTestId("composer-input");
    await fireEvent.input(box, { target: { value: "/usage-limits" } });
    await fireEvent.keyDown(box, { key: "Enter" });
    const notices = screen.getByTestId("composer-notices");
    expect(notices).toContainElement(screen.getByTestId("usage-limits-card"));
    expect(classes(notices)).toEqual(expect.arrayContaining(["px-6", "pb-2"]));
    expect(notices.nextElementSibling).toBe(screen.getByTestId("composer-box"));
    expect(screen.getByRole("form").lastElementChild).toBe(screen.getByTestId("composer-box"));
  });
});

describe("the dock's message box", () => {
  const sub: SubThread = { id: "astra", agent: "astra", title: "Rust host", status: "running", projectId: "repo", lines: [] };

  it("spans the dock edge to edge as its last row, docked under a top divider", () => {
    render(SubThreadView, { sub });
    const form = screen.getByTestId("subthread-direct-form");
    expect(screen.getByTestId("subthread-view").lastElementChild).toBe(form);
    const c = classes(form);
    expect(c).toEqual(expect.arrayContaining(["border-t", "border-line", "bg-surface", "focus-within:border-t-steer"]));
    expect(c.some((k) => /^rounded/.test(k) || /^shadow/.test(k) || /^(px|pb|mx|mb)-/.test(k))).toBe(false);
    // The field is plain text on the box: no pill border of its own.
    const input = screen.getByTestId("subthread-direct-input");
    expect(input.className).not.toMatch(/\b(rounded-full|border)\b/);
    expect(input.className).toMatch(/\bpx-3\b/);
  });

  it("shows a failed send above the box, never below it", async () => {
    vi.spyOn(daemon, "steerSubThread").mockRejectedValue(new Error("nope"));
    render(SubThreadView, { sub });
    const input = screen.getByTestId("subthread-direct-input");
    await fireEvent.input(input, { target: { value: "Run the tests" } });
    await fireEvent.submit(screen.getByTestId("subthread-direct-form"));
    const alert = await screen.findByRole("alert");
    expect(alert.nextElementSibling).toBe(screen.getByTestId("subthread-direct-form"));
    expect(screen.getByTestId("subthread-view").lastElementChild).toBe(screen.getByTestId("subthread-direct-form"));
  });
});
