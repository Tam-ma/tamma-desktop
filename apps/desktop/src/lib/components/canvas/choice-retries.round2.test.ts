import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import QuotaPill from "./QuotaPill.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { BrainWait } from "../../brain/tamma-ai";
import { daemon } from "../../stores/daemon.svelte";
import { usage } from "../../stores/usage.svelte";
import BrainWaitCard from "./BrainWaitCard.svelte";
import QuotaSwitchOffer from "./QuotaSwitchOffer.svelte";
import MergeCommand from "./MergeCommand.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
it.each(["action_approval", "question", "plan_decision", "escalation"] satisfies BrainWait["kind"][])(
  "preserves the person's note after a refused %s answer",
  async (kind) => {
    const wait: BrainWait = {
      waitId: "wait",
      runId: "run",
      stageId: "stage",
      kind,
      actionKey: "write",
      expiresAtMs: 0,
      options: [{ id: "confirm", label: "" }],
      question: "Continue?",
    };
    const onRespond = vi.fn().mockResolvedValueOnce(false).mockResolvedValue(true);
    render(BrainWaitCard, { wait, now: 1, onRespond });
    const input = screen.getByRole("textbox");
    const submit = screen.getByRole("button", { name: "confirm" });
    await fireEvent.input(input, { target: { value: "Keep the original scope." } });
    await fireEvent.click(submit);
    expect(screen.getByRole("alert")).toBeVisible();
    expect(input).toHaveValue("Keep the original scope.");
    await fireEvent.click(submit);
    expect(onRespond).toHaveBeenLastCalledWith("confirm", "Keep the original scope.");
    expect(input).toHaveValue("");
    expect(screen.queryByRole("alert")).toBeNull();
  },
);
it("retries a declined quota switch for the same offer and uses the account's default model", async () => {
  const offer = {
    workflowId: "wf",
    accountId: "first",
    window: null,
    resetsAt: null,
    switchTo: { instanceId: "next-account", offerId: "offer", model: "" },
  };
  usage.snapshot = [];
  const call = vi.spyOn(daemon, "call").mockRejectedValueOnce(new Error("refused")).mockResolvedValue({});
  render(QuotaSwitchOffer, { offer });
  const accept = screen.getByRole("button", { name: /next-account/ });
  await fireEvent.click(accept);
  expect(screen.getByRole("alert")).toBeVisible();
  await fireEvent.click(accept);
  expect(call).toHaveBeenLastCalledWith({
    op: "routing_switch_accept",
    workflow_id: "wf",
    instance_id: "next-account",
    offer_id: "offer",
  });
  expect(screen.getByRole("status")).toHaveTextContent("Switched to next-account");
});
it("shows the merge copy confirmation only after writing the command and clears it on time", async () => {
  vi.useFakeTimers();
  const writeText = vi.fn().mockRejectedValueOnce(new Error("unavailable")).mockResolvedValue(undefined);
  vi.stubGlobal("navigator", Object.create(navigator, { clipboard: { value: { writeText } } }));
  render(MergeCommand, { command: "git merge topic", message: "" });
  const copy = screen.getByTestId("ready-to-merge-copy");
  const label = copy.textContent;
  await fireEvent.click(copy);
  expect(copy.textContent).toBe(label);
  await fireEvent.click(copy);
  expect(writeText).toHaveBeenLastCalledWith("git merge topic");
  expect(copy.textContent).not.toBe(label);
  await vi.advanceTimersByTimeAsync(1500);
  expect(copy.textContent).toBe(label);
});

it.each([
  ["ok", 10],
  ["warn", 75],
  ["critical", 99],
  ["unknown", null],
] as const)("opens the full Limits view from a %s provider meter", async (level, sessionPct) => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  daemon.state.quota = { provider: "codex", account: "team", weeklyPct: null, level, sessionPct };
  ui.closeView();
  render(QuotaPill);
  const meter = screen.getByTestId("quota-pill");
  expect(meter).toHaveAccessibleName(
    expect.stringContaining(sessionPct === null ? "unknown" : sessionPct + "% used"),
  );
  expect(meter).toHaveTextContent(sessionPct === null ? "—" : sessionPct + "%");
  await fireEvent.click(meter);
  await fireEvent.click(await screen.findByTestId("quota-open-full"));
  expect(ui.usageTab).toBe("limits");
  expect(ui.view).toBe("providers");
  expect(meter).toHaveAttribute("aria-expanded", "false");
});
