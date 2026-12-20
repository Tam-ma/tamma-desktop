// #976 A: Send always works, per project. Today `send()` returns early while `sending || session`
// and the Send button is disabled the same way, and `sending` is one flag for every project.
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { i18n } from "../../i18n/i18n.svelte";
import { TransportError } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import { projectStoredEvent } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { UiStore, ui } from "../../stores/ui.svelte";
import { createPastedAttachment } from "../../chat/pasted-attachments";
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
  ui.queueEdits = {};
  for (const p of ["repo", "other"]) delete daemon.state.threads[p];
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
  const reason = "Tamma stopped before it finished answering this message. Send it again to have it read.";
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
      { queue_id: "q-1", text: "a", state: "interrupted", reason: "Tamma stopped.", attachments: [] },
      { queue_id: "q-2", text: "b", state: "failed", reason: "attachment could not be saved", attachments: [] },
    ] });
    render(Composer);
    const reasons = await screen.findAllByTestId("chat-queue-reason");
    expect(reasons.map((r) => r.textContent)).toEqual([i18n.t("chat.queue.interruptedReason"), "attachment could not be saved"]);
    expect(reasons[0]).not.toHaveTextContent("stopped");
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
  expect(screen.getByTestId("composer-draft-cut")).toHaveTextContent("first 8,000 characters");
});

/** A daemon with one waiting message, whose state the test moves on. */
function oneWaiting(text = "Use version 2") {
  const lists: Record<string, Items> = { repo: [{ queue_id: "q-2", text, state: "waiting", attachments: [] }] };
  const sent: DaemonOp[] = [];
  const refuse: { with: Error | null } = { with: null };
  vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op === "orc_queue_list") return { items: lists[op.project_id] ?? [] };
    sent.push(op);
    if (refuse.with) throw refuse.with;
    return { state: "waiting" };
  });
  const becomes = async (items: Items) => {
    lists["repo"] = items;
    await daemon.loadQueue("repo");
    await tick();
  };
  return { sent, refuse, becomes };
}

async function edit(text: string): Promise<HTMLElement> {
  const item = await screen.findByTestId("chat-queue-item");
  await fireEvent.click(within(item).getByTestId("chat-queue-edit"));
  const box = within(item).getByTestId("chat-queue-edit-input");
  await fireEvent.input(box, { target: { value: text } });
  return item;
}

it("keeps an edit in progress when Tamma picks the message up, and offers to send it as a new one", async () => {
  const { sent, becomes } = oneWaiting();
  render(Composer);
  await edit("Use version 3, not 2");
  await becomes([{ queue_id: "q-2", text: "Use version 2", state: "picked", attachments: [] }]);
  expect(screen.getByTestId("chat-queue-edit-input")).toHaveValue("Use version 3, not 2");
  expect(screen.getByRole("alert")).toHaveTextContent("Tamma has already picked up the original message");
  // Still there once the reply is over and the item has left the queue.
  await becomes([]);
  expect(screen.queryByTestId("chat-queue-item")).toBeNull();
  expect(screen.getByTestId("chat-queue-edit-input")).toHaveValue("Use version 3, not 2");
  expect(screen.getByRole("alert")).toHaveTextContent("Tamma has already picked up the original message");

  await fireEvent.click(screen.getByTestId("chat-queue-send-edit"));
  await waitFor(() => expect(sent).toContainEqual(expect.objectContaining({ op: "orc_queue_enqueue", project_id: "repo", text: "Use version 3, not 2" })));
  await waitFor(() => expect(screen.queryByTestId("chat-queue-edit-input")).toBeNull());
});

it("lets the person drop an edit Tamma was too quick for", async () => {
  const { sent, becomes } = oneWaiting();
  render(Composer);
  await edit("Use version 3");
  await becomes([]);
  await fireEvent.click(screen.getByTestId("chat-queue-discard-edit"));
  expect(screen.queryByTestId("chat-queue-edit-input")).toBeNull();
  expect(sent).toEqual([]);
});

it("keeps the typed edit when Save comes too late, and the error outlives the item", async () => {
  const { refuse, becomes } = oneWaiting();
  render(Composer);
  const item = await edit("Use version 3");
  refuse.with = new TransportError("CHAT.QUEUE.READ", "This message can no longer be changed: Tamma has already read it.");
  await fireEvent.click(within(item).getByTestId("chat-queue-save"));
  await becomes([]);
  expect(await screen.findByTestId("chat-queue-edit-input")).toHaveValue("Use version 3");
  expect(screen.getByRole("alert")).toBeVisible();
});

it("an error about a message stays after the message has left the queue", async () => {
  const { refuse, becomes } = oneWaiting();
  render(Composer);
  const item = await screen.findByTestId("chat-queue-item");
  refuse.with = new TransportError("CHAT.QUEUE.READ", "x");
  await fireEvent.click(within(item).getByTestId("chat-queue-remove"));
  await becomes([]);
  expect(screen.getByRole("alert")).toHaveTextContent("Tamma has already read this message");
});

it.each([
  ["CHAT.QUEUE.FULL", "already waiting", "50"],
  ["CHAT.TEXT.TOO_LONG", "longer than 8,000 characters", "8000"],
])("says why Send was refused (%s), in English and in Arabic", async (code, english, arabic) => {
  mockQueue({}, async () => { throw new TransportError(code, "daemon words"); });
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "One more" } });
  await fireEvent.click(screen.getByTestId("composer-send"));
  expect(await screen.findByRole("alert")).toHaveTextContent(english);
  expect(box).toHaveValue("One more");
  i18n.setExperimental(["arabic"]);
  i18n.setLocale("ar");
  try {
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    await fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(arabic));
    expect(screen.getByRole("alert")).toHaveTextContent(/[\u0600-\u06FF]/);
    expect(screen.getByRole("alert")).not.toHaveTextContent("daemon words");
  } finally {
    i18n.setLocale("en");
    i18n.setExperimental([]);
  }
});

it.each([
  ["CHAT.TEXT.TOO_LONG", "longer than 8,000 characters"],
  ["CHAT.QUEUE.FULL", "already waiting"],
  ["CHAT.QUEUE.PERSON_ONLY", "Only you can change this message"],
])("says why a change was refused (%s)", async (code, english) => {
  const { refuse } = oneWaiting();
  render(Composer);
  const item = await edit("Use version 3");
  refuse.with = new TransportError(code, "daemon words");
  await fireEvent.click(within(item).getByTestId("chat-queue-save"));
  expect(await screen.findByRole("alert")).toHaveTextContent(english);
  expect(within(item).getByTestId("chat-queue-edit-input")).toHaveValue("Use version 3");
});

it("typing on and pasting during a send keeps only what was added", async () => {
  let stored: (() => void) | null = null;
  const call = mockQueue({}, () => new Promise((resolve) => { stored = () => resolve({ state: "waiting" }); }));
  ui.addAttachment("repo", createPastedAttachment("first file\n", []));
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "Check the docs" } });
  await fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(stored).not.toBeNull());
  await fireEvent.input(box, { target: { value: "Check the docs and the changelog" } });
  ui.addAttachment("repo", createPastedAttachment("second file\n", ui.attachmentsFor("repo")));
  stored!();
  await waitFor(() => expect(box).toHaveValue("and the changelog"));
  expect(ui.attachmentsFor("repo").map((a) => a.content)).toEqual(["second file\n"]);
  const sent = call.mock.calls.map(([op]) => op).filter((op) => op.op === "orc_queue_enqueue");
  expect(sent).toHaveLength(1);
  expect(sent[0]).toMatchObject({ text: "Check the docs", attachments: [{ content: "first file\n" }] });
});

it("sends what was in the box at the press, even when the person types on at once", async () => {
  let checked: (() => void) | null = null;
  vi.spyOn(tammaAi, "refresh").mockImplementation(() => new Promise<void>((resolve) => { checked = resolve; }));
  const call = mockQueue({}, async () => ({ state: "waiting" }));
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "Ship it" } });
  await fireEvent.click(screen.getByTestId("composer-send"));
  await fireEvent.input(box, { target: { value: "Ship it\nand tell the team" } });
  checked!();
  await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "orc_queue_enqueue", text: "Ship it" })));
  await waitFor(() => expect(box).toHaveValue("and tell the team"));
});

it("a press after a lost acknowledgement is the same message, until its text changes", async () => {
  let fail = true;
  const call = mockQueue({}, async () => {
    if (fail) throw new TransportError("DAEMON.TIMEOUT", "no answer");
    return { state: "waiting" };
  });
  const ids = () => call.mock.calls.flatMap(([op]) => (op.op === "orc_queue_enqueue" ? [op.command_id] : []));
  render(Composer);
  const box = screen.getByTestId("composer-input");
  const send = screen.getByTestId("composer-send");
  const press = async (n: number) => {
    await waitFor(() => expect(send).toBeEnabled());
    await fireEvent.click(send);
    await waitFor(() => expect(ids()).toHaveLength(n));
  };
  await fireEvent.input(box, { target: { value: "Rename the button" } });
  await press(1);
  await press(2);
  expect(ids()[1]).toBe(ids()[0]);
  await fireEvent.input(box, { target: { value: "Rename the label" } });
  await press(3);
  expect(ids()[2]).not.toBe(ids()[0]);
  fail = false;
  await press(4);
  expect(ids()[3]).toBe(ids()[2]);
  // Stored: the same words again are a new message.
  await waitFor(() => expect(box).toHaveValue(""));
  await fireEvent.input(box, { target: { value: "Rename the label" } });
  await press(5);
  expect(ids()[4]).not.toBe(ids()[3]);
});

it("works from the keyboard: focus follows Edit, Save, Escape and Remove", async () => {
  const lists: Record<string, Items> = {
    repo: [
      { queue_id: "q-1", text: "First", state: "waiting", attachments: [] },
      { queue_id: "q-2", text: "Second", state: "waiting", attachments: [] },
    ],
  };
  const sent: DaemonOp[] = [];
  vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op === "orc_queue_list") return { items: lists["repo"] };
    sent.push(op);
    if (op.op === "orc_queue_remove") lists["repo"] = lists["repo"]!.filter((i) => i["queue_id"] !== op.queue_id);
    return {};
  });
  render(Composer);
  const editButton = async (name: string) => screen.findByRole("button", { name: `Edit: ${name}` });
  const input = () => screen.getByTestId("chat-queue-edit-input");

  await fireEvent.click(await editButton("First"));
  await waitFor(() => expect(input()).toHaveFocus());
  await fireEvent.keyDown(input(), { key: "Escape" });
  await waitFor(async () => expect(await editButton("First")).toHaveFocus());
  expect(sent).toEqual([]);

  await fireEvent.click(await editButton("Second"));
  await fireEvent.input(input(), { target: { value: "Second, changed" } });
  await fireEvent.keyDown(input(), { key: "Enter", ctrlKey: true });
  await waitFor(() => expect(sent).toEqual([{ op: "orc_queue_edit", project_id: "repo", queue_id: "q-2", text: "Second, changed" }]));
  await waitFor(async () => expect(await editButton("Second")).toHaveFocus());

  await fireEvent.click(screen.getByRole("button", { name: "Remove: First" }));
  await waitFor(async () => expect(await editButton("Second")).toHaveFocus());
  await fireEvent.click(screen.getByRole("button", { name: "Remove: Second" }));
  await waitFor(() => expect(screen.getByTestId("composer-input")).toHaveFocus());
});

it("announces what happens to a message", async () => {
  const { becomes } = oneWaiting();
  render(Composer);
  await screen.findByTestId("chat-queue-item");
  const spoken = () => screen.getByTestId("chat-queue-announcement").textContent;
  await becomes([{ queue_id: "q-2", text: "Use version 2", state: "picked", attachments: [] }]);
  expect(spoken()).toBe("Being read: Use version 2");
  await becomes([{ queue_id: "q-2", text: "Use version 2", state: "failed", reason: "No answer.", attachments: [] }]);
  expect(spoken()).toBe("Not answered: Use version 2");
  await becomes([]);
  expect(screen.getByTestId("chat-queue-announcement")).toHaveAttribute("aria-live", "polite");
});

it("the thread shows a sent file's full content", async () => {
  const call = mockQueue({}, async () => ({ state: "waiting" }));
  ui.addAttachment("repo", createPastedAttachment("line 1\nline 2\n", []));
  render(Composer);
  await fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "orc_queue_enqueue" })));
  const op = call.mock.calls.map(([o]) => o).find((o) => o.op === "orc_queue_enqueue");
  const commandId = op?.op === "orc_queue_enqueue" ? op.command_id : undefined;
  // The daemon's event carries a preview only.
  projectStoredEvent(daemon.state, {
    event_id: "e-1", seq: "1", type: "ORC.MESSAGE.SUBMITTED", schema_version: 1, correlation_id: "",
    recorded_at: "2026-12-20T10:00:00Z", tags: [],
    payload: { projectId: "repo", text: "", commandId, messageId: "m-1", attachments: [{ id: "a-1", name: "pasted-1.txt", sizeBytes: 14, lineCount: 2, preview: "line 1" }] },
  }, []);
  const row = daemon.state.threads["repo"]?.find((r) => r.id === commandId);
  expect(row?.kind === "message" ? row.attachments?.map((a) => a.content) : null).toEqual(["line 1\nline 2\n"]);
});

it("keeps what is typed when the box loses focus", async () => {
  mockQueue({});
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "Half a thought" } });
  await fireEvent.blur(box);
  expect(new UiStore(localStorage).draftFor("repo")).toBe("Half a thought");
});

it("a message written before Tamma's question does not show as its answer", () => {
  const event = (n: number, type: string, payload: Record<string, unknown>) =>
    projectStoredEvent(daemon.state, {
      event_id: `e-${n}`, seq: String(n), type, schema_version: 1, correlation_id: "",
      recorded_at: "2026-12-20T10:00:00Z", tags: [], payload: { projectId: "repo", ...payload },
    }, []);
  const question = () => daemon.state.threads["repo"]?.find((r) => r.kind === "message" && r.asks);
  const answer = () => { const q = question(); return q?.kind === "message" ? q.answeredText : "no question"; };
  event(1, "ORC.MESSAGE.APPENDED", { text: "Use the staging database?", asks: true, messageId: "m-1" });
  event(2, "ORC.MESSAGE.SUBMITTED", { text: "ok", commandId: "c-2", messageId: "m-2", beforeQuestion: true });
  expect(answer()).toBeUndefined();
  event(3, "ORC.MESSAGE.SUBMITTED", { text: "Yes, staging", commandId: "c-3", messageId: "m-3" });
  expect(answer()).toBe("Yes, staging");
});
