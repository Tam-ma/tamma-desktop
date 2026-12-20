// #976 A: Send always works, per project. Today `send()` returns early while `sending || session`
// and the Send button is disabled the same way, and `sending` is one flag for every project.
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "./Composer.svelte";

type Items = Record<string, unknown>[];

function mockQueue(lists: Record<string, Items>, enqueue?: (op: DaemonOp) => Promise<unknown>) {
  return vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op === "orc_queue_list") return { items: lists[op.project_id] ?? [] };
    if (op.op === "orc_queue_enqueue" && enqueue) return enqueue(op);
    return { state: "waiting" };
  });
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.chatSessions = {};
  daemon.chatQueues = {};
  for (const p of ["repo", "other"]) {
    ui.setDraft(p, "");
    ui.setAttachments(p, []);
  }
  ui.usageCard = false;
  tammaAi.status = null;
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  tammaAi.status = null;
});

it("sends while Tamma is replying: the message is stored at once and shows as waiting", async () => {
  daemon.chatSessions = { repo: "turn-1" };
  const lists: Record<string, Items> = {};
  const call = mockQueue(lists, async (op) => {
    lists["repo"] = [{ queue_id: "q-1", text: (op as { text: string }).text, state: "waiting", attachments: [] }];
    return { queue_id: "q-1", state: "waiting", position: 1 };
  });
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "Also check the docs" } });
  const send = screen.getByTestId("composer-send");
  expect(send).toBeEnabled();
  await fireEvent.click(send);
  await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "orc_queue_enqueue", project_id: "repo", text: "Also check the docs" })));
  const item = await screen.findByTestId("chat-queue-item");
  expect(item).toHaveAttribute("data-state", "waiting");
  expect(item).toHaveTextContent("Waiting");
  expect(item).toHaveTextContent("Also check the docs");
  await waitFor(() => expect(box).toHaveValue(""));
  // Stop is still there for the reply that runs.
  expect(screen.getByTestId("composer-stop")).toBeVisible();
});

it("a send still on its way in one project never holds another project's Send", async () => {
  const call = mockQueue({}, () => new Promise(() => {}));
  render(Composer);
  await fireEvent.input(screen.getByTestId("composer-input"), { target: { value: "Slow send" } });
  await fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "orc_queue_enqueue" })));
  expect(screen.getByTestId("composer-send")).toBeDisabled();

  daemon.state.activeProjectId = "other";
  await tick();
  await fireEvent.input(screen.getByTestId("composer-input"), { target: { value: "Another project" } });
  expect(screen.getByTestId("composer-send")).toBeEnabled();
});

it("edits or removes a waiting message; one Tamma is reading cannot be changed", async () => {
  const call = mockQueue({
    repo: [
      { queue_id: "q-1", text: "Start the release", state: "picked", attachments: [] },
      { queue_id: "q-2", text: "Use version 2", state: "waiting", attachments: ["pasted-1.txt"] },
    ],
  });
  render(Composer);
  const [picked, waiting] = await screen.findAllByTestId("chat-queue-item");
  expect(picked).toHaveTextContent("Being read");
  expect(within(picked!).queryByTestId("chat-queue-edit")).toBeNull();
  expect(within(picked!).queryByTestId("chat-queue-remove")).toBeNull();
  expect(waiting).toHaveTextContent("pasted-1.txt");

  await fireEvent.click(within(waiting!).getByTestId("chat-queue-edit"));
  await fireEvent.input(within(waiting!).getByTestId("chat-queue-edit-input"), { target: { value: "Use version 3" } });
  await fireEvent.click(within(waiting!).getByTestId("chat-queue-save"));
  await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "orc_queue_edit", project_id: "repo", queue_id: "q-2", text: "Use version 3" }));

  await fireEvent.click(await within(waiting!).findByTestId("chat-queue-remove"));
  await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "orc_queue_remove", project_id: "repo", queue_id: "q-2" }));
});

it("says why a message was not read and sends it again only when the person asks", async () => {
  const reason = "Tamma restarted while it was answering this message. Send it again to have it read.";
  const call = mockQueue({ repo: [{ queue_id: "q-9", text: "Triage ISSUE-7", state: "interrupted", reason, attachments: [] }] });
  render(Composer);
  const item = await screen.findByTestId("chat-queue-item");
  expect(within(item).getByTestId("chat-queue-reason")).toHaveTextContent(reason);
  expect(call).not.toHaveBeenCalledWith(expect.objectContaining({ op: "orc_queue_send_again" }));
  await fireEvent.click(within(item).getByTestId("chat-queue-send-again"));
  await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "orc_queue_send_again", project_id: "repo", queue_id: "q-9" }));
});

it("says why a message failed in the daemon's words, and a cut-off one in the person's language", async () => {
  i18n.setExperimental(["arabic"]);
  i18n.setLocale("ar");
  try {
    mockQueue({ repo: [
      { queue_id: "q-1", text: "a", state: "interrupted", reason: "Tamma restarted.", attachments: [] },
      { queue_id: "q-2", text: "b", state: "failed", reason: "attachment could not be saved", attachments: [] },
    ] });
    render(Composer);
    const reasons = await screen.findAllByTestId("chat-queue-reason");
    expect(reasons.map((r) => r.textContent)).toEqual([i18n.t("chat.queue.interruptedReason"), "attachment could not be saved"]);
    expect(reasons[0]).not.toHaveTextContent("restarted");
  } finally {
    i18n.setLocale("en");
    i18n.setExperimental([]);
  }
});

it("says when a change could not be made because Tamma picked the message up", async () => {
  vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op === "orc_queue_list") return { items: [{ queue_id: "q-2", text: "Use version 2", state: "waiting", attachments: [] }] };
    throw new Error("This message can no longer be changed: Tamma has already picked it up.");
  });
  render(Composer);
  const item = await screen.findByTestId("chat-queue-item");
  await fireEvent.click(within(item).getByTestId("chat-queue-remove"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Tamma may have picked it up already");
});

it("says when a draft is longer than what is kept across a restart", async () => {
  mockQueue({});
  ui.setDraft("repo", "x".repeat(8_001));
  render(Composer);
  expect(screen.getByTestId("composer-draft-cut")).toHaveTextContent("Only the first 8,000 characters");
});
