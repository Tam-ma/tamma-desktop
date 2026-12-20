// #976 B: Stop is there for the whole reply and acts without the model. Today the button needs a
// live provider turn (`daemon.chatSessions`), so it is missing before the turn starts and while
// Tamma runs its own tools, and it cancels that one provider turn (`provider_turn_cancel`).
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "./Composer.svelte";

const READING = { queue_id: "q-1", reply_id: "reply-1", text: "Start the release", state: "picked", attachments: [] };

/** The daemon's queue, and what it answers to a Stop. */
function mockDaemon(items: Record<string, unknown>[], stop: () => Promise<unknown>) {
  const answer = async (op: DaemonOp): Promise<unknown> => {
    if (op.op === "orc_queue_list") return { items };
    if ((op.op as string) === "orc_stop") return stop();
    return {};
  };
  vi.spyOn(daemon, "request").mockImplementation((async (_: string, args: { op: DaemonOp }) => answer(args.op)) as never);
  return vi.spyOn(daemon, "call").mockImplementation(answer);
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.chatSessions = {};
  daemon.chatQueues = {};
  ui.setDraft("repo", "");
  ui.setAttachments("repo", []);
  ui.usageCard = false;
  tammaAi.status = null;
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("offers Stop while a message is being read, with no provider turn live", async () => {
  mockDaemon([READING], async () => ({ outcome: "reply_stopped", runs: [] }));
  render(Composer);
  expect(await screen.findByTestId("composer-stop")).toBeVisible();
});

it("stops the reply it was pressed for, by id, not a provider turn", async () => {
  const call = mockDaemon([READING], async () => ({ outcome: "reply_stopped", runs: [] }));
  daemon.chatSessions = { repo: "turn-1" };
  render(Composer);
  await screen.findByTestId("chat-queue-item");
  await fireEvent.click(await screen.findByTestId("composer-stop"));
  await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "orc_stop", project_id: "repo", reply_id: "reply-1" }));
  expect(call).not.toHaveBeenCalledWith(expect.objectContaining({ op: "provider_turn_cancel" }));
});

it("offers no Stop when only waiting messages are left", async () => {
  mockDaemon([{ ...READING, state: "waiting", reply_id: null }], async () => ({}));
  render(Composer);
  await screen.findByTestId("chat-queue-item");
  await tick();
  expect(screen.queryByTestId("composer-stop")).toBeNull();
});
