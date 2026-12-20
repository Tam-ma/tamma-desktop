// #976 B: the run completion card and the Settings box send through the project's chat queue,
// like the message box: in order, never beside another reply, and kept when Tamma stops. Both
// call `orc.chat` directly today.
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { RunCompletionItem } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import SettingsAskBox from "../settings/SettingsAskBox.svelte";
import RunCompletionCard from "./RunCompletionCard.svelte";

const completion: RunCompletionItem = {
  kind: "completion", id: "completion", at: 1, projectId: "source", workflowId: "run",
  verdict: "not_finished", checks: [], askedItems: [], summary: "Needs attention",
  nextStep: { action: "continue", label: "Continue cleaning up the warnings" },
};

/** Records what reaches the daemon; `enqueue` answers each `orc.queue.enqueue`. */
function mockDaemon(enqueue: () => Promise<unknown> = async () => ({ state: "waiting" })) {
  return vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op === "orc_queue_enqueue") return enqueue();
    if (op.op === "orc_queue_list") return { items: [] };
    return {};
  });
}
const sent = (call: ReturnType<typeof mockDaemon>, op: string) =>
  call.mock.calls.map(([o]) => o).filter((o) => o.op === op) as Record<string, unknown>[];

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = ["source", "other"].map((id) => ({
    id, name: id, scratch: false, branch: "main", pr: null, status: "running",
    currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
  }));
  daemon.state.activeProjectId = "other";
  daemon.chatQueues = {};
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("sends a run's next step through the queue of the run's own project", async () => {
  const call = mockDaemon();
  render(RunCompletionCard, { props: { completion } });
  await fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  await waitFor(() => expect(sent(call, "orc_queue_enqueue")).toEqual([
    expect.objectContaining({ project_id: "source", text: "Continue cleaning up the warnings", command_id: expect.any(String) }),
  ]));
  expect(sent(call, "orc_chat")).toEqual([]);
});

it("sends a settings request through the queue and says it was sent", async () => {
  const call = mockDaemon();
  render(SettingsAskBox);
  await fireEvent.input(screen.getByTestId("settings-ask-input"), { target: { value: "  Use fewer agents  " } });
  await fireEvent.click(screen.getByTestId("settings-ask-submit"));
  expect(await screen.findByTestId("settings-ask-answer")).toHaveTextContent("Your request was sent to the project chat.");
  expect(sent(call, "orc_queue_enqueue")).toEqual([
    expect.objectContaining({ project_id: "other", text: "Help me configure my desktop settings. Use fewer agents" }),
  ]);
  expect(sent(call, "orc_chat")).toEqual([]);
});

it("keeps a settings request that could not be sent, and sends it again as the same message", async () => {
  let fail = true;
  const call = mockDaemon(async () => {
    if (fail) throw new Error("The connection closed.");
    return { state: "waiting" };
  });
  render(SettingsAskBox);
  const box = screen.getByTestId("settings-ask-input") as HTMLInputElement;
  await fireEvent.input(box, { target: { value: "Use fewer agents" } });
  await fireEvent.click(screen.getByTestId("settings-ask-submit"));
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(box.value).toBe("Use fewer agents");
  fail = false;
  await fireEvent.click(screen.getByTestId("settings-ask-submit"));
  await waitFor(() => expect(box.value).toBe(""));
  const ids = sent(call, "orc_queue_enqueue").map((o) => o["command_id"]);
  expect(ids).toHaveLength(2);
  expect(ids[0]).toEqual(expect.any(String));
  expect(ids[1]).toBe(ids[0]);
});
