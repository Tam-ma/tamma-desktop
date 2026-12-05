import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { defaultFastDecisionSettings } from "../../decisions/fast-decisions";
import { daemon } from "../../stores/daemon.svelte";
import FastDecisionsPanel from "./FastDecisionsPanel.svelte";

beforeEach(() => {
  daemon.state.fastDecisions = defaultFastDecisionSettings();
  daemon.state.fastDecisions.consent = true;
  daemon.state.fastDecisionKeyPresent = true;
  vi.spyOn(daemon, "loadFastDecisionSettings").mockResolvedValue(daemon.state.fastDecisions);
  vi.spyOn(daemon, "checkFastDecisionKey").mockResolvedValue({ present: true, last4: null });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([
  [false, true, "fast-decisions-open-setup"], [true, false, "fast-decisions-open-setup-key"],
] as const)("takes a person from the points tab to the missing setup requirement", async (consent, key, button) => {
  daemon.state.fastDecisions.consent = consent;
  daemon.state.fastDecisionKeyPresent = key;
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  await fireEvent.click(screen.getByTestId(button));
  expect(screen.getByTestId("fast-decisions-consent-card")).toBeVisible();
  expect(screen.queryByTestId("fast-decisions-points-list")).toBeNull();
});

it("reports a refused privacy-mode change while preserving the confirmed policy", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue("offline");
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-privacy-mode"));
  expect(await screen.findByTestId("fast-decisions-privacy-mode-error")).toHaveTextContent("Could not update privacy mode.");
  expect(daemon.state.fastDecisions.contextMode).toBe("full");
});

it("removes one model pair from the confirmed point policy and keeps the other pair", async () => {
  daemon.state.fastDecisions.points.P3.role_models = {
    coding: { small: "small", large: "large" }, tests: { small: "quick", large: "complete" },
  };
  let wire: unknown;
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command !== "daemon_call" || !("op" in args) || args.op.op !== "config_set_local" || args.op.path !== "decisions.P3") throw new Error("Wrong decision policy");
    wire = args.op.value;
    return { generation: 3 };
  });
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  await fireEvent.click(screen.getByTestId("fast-decision-p3-pairs-toggle"));
  await fireEvent.click(screen.getByTestId("fast-decision-p3-pair-remove-coding"));
  await waitFor(() => expect(screen.queryByTestId("fast-decision-p3-pair-coding")).toBeNull());
  expect(wire).toMatchObject({ role_models: { tests: { small: "quick", large: "complete" } } });
  expect(daemon.state.fastDecisions.points.P3.role_models).toEqual({ tests: { small: "quick", large: "complete" } });
  expect(screen.getByTestId("fast-decision-p3-pair-tests")).toHaveTextContent("quick / complete");
});

// BUG: after a refused model pair write the panel clears both model fields, losing the unsaved pair.
it.fails("preserves both model choices so the person can retry a refused pair", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue(new Error("Refused pair"));
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  await fireEvent.click(screen.getByTestId("fast-decision-p3-pairs-toggle"));
  for (const [field, value] of [["role", "tests"], ["small", "quick"], ["large", "complete"]]) {
    await fireEvent.input(screen.getByTestId("fast-decision-p3-" + field + "-input"), { target: { value } });
  }
  await fireEvent.click(screen.getByTestId("fast-decision-p3-pair-save"));
  expect(await screen.findByTestId("fast-decisions-point-error")).toHaveTextContent("Refused pair");
  expect(daemon.state.fastDecisions.points.P3.role_models).toEqual({});
  expect(screen.getByTestId("fast-decision-p3-small-input")).toHaveValue("quick");
  expect(screen.getByTestId("fast-decision-p3-large-input")).toHaveValue("complete");
});

it("lets a person retry opening the key settings after the host refuses to launch the browser", async () => {
  const opened: string[] = [];
  let available = false;
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd !== "open_external" || !("url" in args)) throw new Error("Unexpected host action");
    if (!available) throw new Error("Browser unavailable");
    opened.push(args.url);
    return null;
  });
  render(FastDecisionsPanel);
  const link = screen.getByTestId("fast-decisions-get-key");
  await fireEvent.click(link);
  expect(opened).toHaveLength(0);
  expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("Key saved");
  available = true;
  await fireEvent.click(link);
  expect(opened).toEqual(["https://console.typesafe.ai/settings/keys"]);
});
