import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { defaultFastDecisionSettings, type DecisionKeyVerifyStatus } from "../../decisions/fast-decisions";
import { daemon } from "../../stores/daemon.svelte";
import FastDecisionsPanel from "./FastDecisionsPanel.svelte";

beforeEach(() => {
  daemon.state.fastDecisions = { ...defaultFastDecisionSettings(), consent: true };
  daemon.state.fastDecisionKeyPresent = true;
  daemon.state.fastDecisionKeyLast4 = "0000";
  vi.spyOn(daemon, "loadFastDecisionSettings").mockResolvedValue(daemon.state.fastDecisions);
  vi.spyOn(daemon, "checkFastDecisionKey").mockResolvedValue({ present: true, last4: "0000" });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const outcomes = {
  valid: "Key works",
  rejected: "TypeSafe rejected this key",
  rate_limited: "TypeSafe is temporarily busy",
  missing: "No TypeSafe key is saved",
  unreachable: "Could not reach TypeSafe",
} satisfies Record<DecisionKeyVerifyStatus, string>;

it.each(Object.entries(outcomes))("shows the daemon's %s verification outcome", async (status, message) => {
  vi.spyOn(daemon, "request").mockResolvedValue({ status, valid: status === "valid" });
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-key-check"));
  const result = await screen.findByTestId("fast-decisions-key-check-result");
  expect(result).toHaveTextContent(message);
  expect(result).toHaveAttribute("role", status === "valid" ? "status" : "alert");
  expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent(status === "missing" ? "No key" : "Key saved");
});

it("discards a canceled replacement and preserves the current key when removal fails", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue(new Error("Key store is locked"));
  render(FastDecisionsPanel);
  const replace = screen.getByTestId("fast-decisions-key-replace");
  await fireEvent.click(replace);
  await fireEvent.input(screen.getByTestId("fast-decisions-key-input"), { target: { value: "sample" } });
  await fireEvent.click(screen.getByTestId("fast-decisions-key-replace-cancel"));
  await fireEvent.click(replace);
  expect(screen.getByTestId("fast-decisions-key-input")).toHaveValue("");
  await fireEvent.click(screen.getByTestId("fast-decisions-key-clear"));
  await fireEvent.click(screen.getByTestId("fast-decisions-key-clear-confirm"));
  expect(await screen.findByTestId("fast-decisions-key-error")).toHaveTextContent("Key store is locked");
  expect(screen.getByTestId("fast-decisions-key-last4")).toHaveTextContent("0000");
});

it("reports unavailable settings and key status in both tabs", async () => {
  vi.mocked(daemon.loadFastDecisionSettings).mockRejectedValue(new Error("Offline"));
  vi.mocked(daemon.checkFastDecisionKey).mockRejectedValue(new Error("Store unavailable"));
  render(FastDecisionsPanel);
  expect(await screen.findByTestId("fast-decisions-load-error")).toHaveTextContent("Could not load fast decision settings");
  expect(await screen.findByTestId("fast-decisions-key-error")).toHaveTextContent("Store unavailable");
  expect(screen.queryByTestId("fast-decisions-key-last4")).toBeNull();
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  expect(screen.getByTestId("fast-decisions-key-unavailable-notice")).toHaveTextContent("standard rules");
});

it("keeps the active consent and decision policy when their writes fail", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue(new Error("Settings are read-only"));
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-consent-revoke"));
  expect(await screen.findByTestId("fast-decisions-consent-error")).toHaveTextContent("Settings are read-only");
  expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent accepted");
  await fireEvent.click(screen.getByTestId("fast-decisions-act-toggle"));
  expect(await screen.findByTestId("fast-decisions-act-error")).toHaveTextContent("Settings are read-only");
  expect(screen.getByTestId("fast-decisions-act-toggle")).toHaveAttribute("aria-checked", "false");
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  const toggle = screen.getByTestId("fast-decisions-point-toggle-P3");
  await fireEvent.click(toggle);
  expect(await screen.findByTestId("fast-decisions-point-error")).toHaveTextContent("Settings are read-only");
  expect(toggle).toHaveAttribute("aria-checked", "false");
});

it("puts a point's saved mode back in its select after a refused mode change", async () => {
  daemon.state.fastDecisions.points.P4 = { ...daemon.state.fastDecisions.points.P4, mode: "observe" };
  vi.spyOn(daemon, "setFastDecisionPoint").mockRejectedValue(new Error("Settings write refused"));
  render(FastDecisionsPanel);
  await fireEvent.click(screen.getByTestId("fast-decisions-tab-points"));
  const select = screen.getByTestId("fast-decision-mode-P4");
  expect(select).toHaveValue("observe");
  await fireEvent.change(select, { target: { value: "recommend" } });
  expect(await screen.findByText("Settings write refused")).toBeVisible();
  expect(select).toHaveValue("observe");
});
