import { reversible } from "../../reversible/actions.svelte";
import { normalizeBrainStatus } from "../../brain/tamma-ai";
import { tammaAi } from "../../brain/brain.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import StatusBar from "./StatusBar.svelte";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  ui.notice = null;
  ui.policyToast = null;
});
it("displays measured native latency, diagnoses slow replies and clears the reading when a sample fails", async () => {
  vi.useFakeTimers();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.native = true;
  daemon.connection.phase = "idle";
  let complete!: () => void;
  let fail!: (error: Error) => void;
  const request = vi.spyOn(daemon, "request").mockImplementation(
    () =>
      new Promise((resolve, reject) => {
        complete = () => resolve(null);
        fail = reject;
      }),
  );
  const view = render(StatusBar);
  expect(request).toHaveBeenCalledWith("daemon_status", { reportOnly: true });
  await vi.advanceTimersByTimeAsync(180);
  complete();
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByTestId("status-latency")).toHaveTextContent("180");
  await fireEvent.click(screen.getByTestId("status-diagnose"));
  expect(ui.notice?.message).toContain("180");
  await vi.advanceTimersByTimeAsync(9820);
  fail(new Error("offline"));
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.queryByTestId("status-diagnose")).toBeNull();
  ui.policyToast = {
    change: { id: "change", old: null, new: 75, at: 1, actor: "tester", surface: "settings" },
    workflows: ["Build", "Review"],
  };
  await tick();
  // The policy toast now lives in App's in-flow toast stack (v0141-toasts-and-composer.test.ts),
  // so the status bar must not render its own copy.
  expect(screen.queryByTestId("policy-toast")).toBeNull();
  // One provider-health control replaces the separate ⇆ switch counter (provider-health.test.ts).
  expect(screen.queryByTestId("failover-indicator")).toBeNull();
  expect(screen.getByTestId("provider-health")).toBeInTheDocument();
  view.unmount();
  request.mockClear();
  await vi.advanceTimersByTimeAsync(10000);
  expect(request).not.toHaveBeenCalled();
});

it("opens the persistent history drawer and the Tamma AI settings from the status bar", async () => {
  daemon.connection.native = false;
  daemon.connection.phase = "connected";
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
  tammaAi.status = normalizeBrainStatus({ tamma_ai_enabled: true, signed_in: true });
  tammaAi.waits = [
    {
      runId: "wf",
      waitId: "wait",
      stageId: "step",
      kind: "question",
      options: [],
      actionKey: null,
      expiresAtMs: null,
      question: "Which scope?",
    },
  ];
  render(StatusBar);
  expect(screen.getByTestId("tamma-ai-waits-count")).toHaveTextContent("1");
  await fireEvent.click(screen.getByTestId("tamma-ai-pill"));
  expect(ui.settingsSection).toBe("tamma-ai");
  await fireEvent.click(screen.getByTestId("history-button"));
  expect(reversible.historyOpen).toBe(true);
  reversible.clear();
  tammaAi.reset();
});

it("requests the native quit prompt and reports an unavailable shell to the person", async () => {
  daemon.connection.native = true;
  daemon.connection.phase = "idle";
  const request = vi.spyOn(daemon, "request").mockImplementation(async (command) => {
    if (command === "quit_ui") throw new Error("Quit prompt unavailable");
    return null;
  });
  render(StatusBar);
  await fireEvent.click(screen.getByTestId("status-quit"));
  expect(request).toHaveBeenCalledWith("quit_ui", {});
  expect(ui.notice).toEqual({ level: "error", message: "Quit prompt unavailable" });
});
