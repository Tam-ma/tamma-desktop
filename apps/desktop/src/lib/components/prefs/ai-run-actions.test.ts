import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainStatus, normalizeBrainWaits } from "../../brain/tamma-ai";
import { daemon } from "../../stores/daemon.svelte";
import TammaAiPanel from "./TammaAiPanel.svelte";

const wait = {
  run_id: "run-4", wait_id: "approve-4", question: "Publish the result?",
  options: [{ id: "continue", label: "Continue" }],
};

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
