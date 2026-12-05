import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainRun, normalizeBrainStatus, normalizeBrainWaits } from "../../brain/tamma-ai";
import { daemon } from "../../stores/daemon.svelte";
import TammaAiPanel from "./TammaAiPanel.svelte";

const wait = {
  run_id: "run-4", wait_id: "approve-4", question: "Publish the result?",
  options: [{ id: "continue", label: "Continue" }],
};
const run = { run_id: "run-4", workflow_id: "checks", status: "running" };

beforeEach(() => {
  tammaAi.reset();
  tammaAi.status = normalizeBrainStatus({
    signed_in: true, seat_tier: "pro", tamma_ai_enabled: true, device_registered: true,
    workflow_consent: true, tamma_ai_entitled: true, seat_refreshable: true,
  });
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  tammaAi.reset();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("sends the displayed wait's choice and note and removes the answered card", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ accepted: true });
  tammaAi.waits = normalizeBrainWaits({ pending: [wait] });
  render(TammaAiPanel);
  expect(screen.getByTestId("brain-wait-question")).toHaveTextContent("Publish the result?");
  await fireEvent.input(screen.getByTestId("brain-wait-answer"), { target: { value: " approved for docs " } });
  await fireEvent.click(screen.getByTestId("brain-wait-option"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: {
    op: "brain_run_respond", run_id: "run-4", wait_id: "approve-4", choice: "continue", answer: "approved for docs",
  } });
  expect(screen.queryByTestId("brain-wait-card")).toBeNull();
});

it("disables the response controls when the displayed deadline passes", async () => {
  vi.useFakeTimers();
  tammaAi.waits = normalizeBrainWaits({ pending: [{ ...wait, expires_at_ms: Date.now() + 900 }] });
  render(TammaAiPanel);
  expect(screen.getByTestId("brain-wait-option")).toBeEnabled();
  await vi.advanceTimersByTimeAsync(1000);
  await tick();
  expect(screen.getByTestId("brain-wait-answer")).toBeDisabled();
  expect(screen.getByTestId("brain-wait-option")).toBeDisabled();
});

it("refreshes run metadata and removes the cancellation action after confirmed cancellation", async () => {
  const request = vi.spyOn(daemon, "request")
    .mockResolvedValueOnce({ ...run, stage_id: "publish", status: "waiting" })
    .mockResolvedValueOnce({ cancelled: true })
    .mockResolvedValueOnce({ ...run, status: "cancelled" });
  tammaAi.lastRun = normalizeBrainRun(run);
  render(TammaAiPanel);
  await fireEvent.click(screen.getByTestId("tamma-ai-run-refresh"));
  expect(screen.getByTestId("tamma-ai-run-state")).toHaveAttribute("data-status", "waiting");
  expect(screen.getByText("publish")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("tamma-ai-run-cancel"));
  await waitFor(() => expect(screen.getByTestId("tamma-ai-run-state")).toHaveAttribute("data-status", "cancelled"));
  expect(request.mock.calls).toEqual([
    ["daemon_call", { op: { op: "brain_run_status", run_id: "run-4" } }],
    ["daemon_call", { op: { op: "brain_run_cancel", run_id: "run-4" } }],
    ["daemon_call", { op: { op: "brain_run_status", run_id: "run-4" } }],
  ]);
  expect(screen.queryByTestId("tamma-ai-run-cancel")).toBeNull();
});
