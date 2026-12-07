/**
 * Every live card of the main chat is a row of the thread, where it happened: requirements
 * runs, debug and coding runs, tool approvals and caller-info notices sit among the messages
 * inside the virtualized stream, stay answerable there, and an arriving card scrolls into view
 * like a new message. There is no separate box of cards between the thread and the composer.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { findChatApprovalCard, showChatApprovalCard } from "../../approvals/anchor";
import { devruns, normalizeRun as devRun } from "../../devruns/devruns.svelte";
import type { MessageItem } from "../../ipc/types";
import { requirements, normalizeRun as requirementsRun } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { normalizeTurnPage } from "../../usage/provider-setup";
import OrcThread from "../canvas/OrcThread.svelte";

const T0 = 1_800_000_000_000;

function message(index: number, at = T0 + index * 1000): MessageItem {
  return { kind: "message", role: "user", id: `m${index}`, text: `Message ${index}`, at, author: "You", streaming: false };
}

function approval(requestId: string, requestedAt: number) {
  const a = normalizeTurnPage({
    turn_id: "turn-1",
    pending_approvals: [{ request: { request_id: requestId, tool_name: "Bash", input: { command: "pnpm test" } }, requested_at_ms: requestedAt, expires_at_ms: null }],
  }).approvals[0]!;
  return { ...a, projectId: "p", subThreadId: null };
}

const rowIds = () => [...screen.getByTestId("orc-stream").querySelectorAll<HTMLElement>("[data-row-id]")].map((r) => r.dataset["rowId"]);

// jsdom has no layout: read the virtualizer's real spacer height and apply its requested offsets.
function mockLayout(scrollEvents = false) {
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
    return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
  });
  const offsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
    return Math.min(offsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
  });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value) {
    offsets.set(this, value);
  });
  vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
    // A browser reports the scroll, which the virtualizer reads to mount the rows in view.
    if (scrollEvents) this.dispatchEvent(new Event("scroll"));
  });
}

async function settleScroll(log: HTMLElement) {
  await tick();
  await vi.advanceTimersByTimeAsync(64);
  await fireEvent.scroll(log);
  await tick();
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = [{ id: "p", name: "p", scratch: false, branch: null, pr: null, status: "running", currentTask: "",
    activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  daemon.state.activeProjectId = "p";
  daemon.approvals = [];
  daemon.callerInfo = [];
  vi.spyOn(daemon, "request").mockResolvedValue({});
  vi.spyOn(daemon, "call").mockResolvedValue({});
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  daemon.approvals = [];
  daemon.callerInfo = [];
  devruns.reset();
  requirements.reset();
  ui.jumpTarget = null;
  Object.assign(daemon.state, initialDaemonState());
});

describe("cards in the main chat", () => {
  it("are rows of the stream, in time order among the messages, with no box of cards under the thread", () => {
    daemon.state.threads["p"] = [message(0, T0), message(1, T0 + 30_000), message(2, T0 + 60_000)];
    requirements.runs = [requirementsRun({ run_id: "req", thread_id: "orc:p", project_id: "p", started_at_ms: T0 + 10_000, waiting_for_you: true })!];
    devruns.runs = [devRun({ run_id: "dev", kind: "debug", thread_id: "orc:p", project_id: "p", started_at_ms: T0 + 40_000, updated_at_ms: T0 + 40_000 })!];
    daemon.approvals = [approval("r1", T0 + 70_000)];
    daemon.callerInfo = [{ id: "turn-1/4", projectId: "p", list: "warn", reason: "auth_challenge", sites: 1, at: T0 + 50_000 }];
    const { container } = render(OrcThread);

    expect(rowIds()).toEqual([
      "m0", "card:requirements:req", "m1", "card:devrun:dev", "card:caller_info:turn-1/4", "m2", "card:approval:turn-1/r1",
    ]);
    const stream = screen.getByTestId("orc-stream");
    for (const id of ["requirements-card", "devrun-card", "caller-info-card", "approval-card"]) {
      expect(within(stream).getByTestId(id)).toBeInTheDocument();
    }
    // The old tray between the thread and the composer is gone.
    expect(container.querySelector("[data-chat-approvals]")).toBeNull();
    const composer = screen.getByTestId("composer-container");
    expect(composer.previousElementSibling?.contains(stream)).toBe(true);
    expect(composer.parentElement?.children).toHaveLength(2);
  });

  it("leaves other projects' cards out", () => {
    daemon.state.threads["p"] = [message(0)];
    daemon.approvals = [{ ...approval("r1", T0 + 5), projectId: "other" }];
    render(OrcThread);
    expect(rowIds()).toEqual(["m0"]);
  });

  it("shows the stream, not the empty state, for a project whose only row is a live card", () => {
    requirements.runs = [requirementsRun({ run_id: "req", thread_id: "orc:p", project_id: "p", started_at_ms: T0, waiting_for_you: true })!];
    render(OrcThread);
    expect(screen.queryByTestId("thread-empty")).toBeNull();
    expect(within(screen.getByTestId("orc-stream")).getByTestId("requirements-card")).toBeInTheDocument();
  });

  it("stay answerable in place: approving answers tammad and the row leaves the thread", async () => {
    daemon.state.threads["p"] = [message(0)];
    daemon.approvals = [approval("r1", T0 + 5_000)];
    render(OrcThread);
    const card = within(screen.getByTestId("orc-stream")).getByTestId("approval-card");
    await fireEvent.click(within(card).getByTestId("approval-approve"));
    expect(daemon.request).toHaveBeenCalledWith("daemon_call", {
      op: { op: "provider_approval_respond", turn_id: "turn-1", request_id: "r1", decision: "allow_once" },
    });
    await waitFor(() => expect(rowIds()).toEqual(["m0"]));
  });

  it("stay answerable in place: a requirements answer goes from the card in the thread", async () => {
    daemon.state.threads["p"] = [message(0)];
    requirements.runs = [requirementsRun({
      run_id: "req", thread_id: "orc:p", project_id: "p", started_at_ms: T0 + 1, waiting_for_you: true,
      wait: { wait_id: "w1", stage_id: "ask", kind: "question", question: "", options: [], questions: [{ id: "q1", text: "Who exports?", options: ["Admins", "Everyone"] }] },
    })!];
    render(OrcThread);
    const card = within(screen.getByTestId("orc-stream")).getByTestId("requirements-card");
    const pick = within(card).getAllByTestId("requirements-suggested")[0]!;
    await fireEvent.click(pick);
    expect(pick).toHaveAttribute("aria-pressed", "true");
  });

  it("an arriving approval scrolls the chat to it, even after the person scrolled up", async () => {
    vi.useFakeTimers();
    mockLayout();
    daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i));
    render(OrcThread);
    const log = screen.getByTestId("orc-stream");
    await settleScroll(log);
    log.scrollTop = 0;
    await fireEvent.scroll(log);
    expect(log.scrollTop).toBe(0);

    daemon.approvals = [approval("r1", T0 + 100_000)];
    await settleScroll(log);
    expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
    expect(rowIds().at(-1)).toBe("card:approval:turn-1/r1");
    expect(within(log).getByTestId("approval-card")).toBeInTheDocument();
  });

  it("a card that stops waiting does not move the view", async () => {
    vi.useFakeTimers();
    mockLayout();
    daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i));
    daemon.approvals = [approval("r1", T0 + 100_000)];
    render(OrcThread);
    const log = screen.getByTestId("orc-stream");
    await settleScroll(log);
    log.scrollTop = 0;
    await fireEvent.scroll(log);
    daemon.approvals = [];
    await settleScroll(log);
    expect(log.scrollTop).toBe(0);
  });
});

describe("the dock's link to the approval card in the thread", () => {
  it("finds the card inside the stream", () => {
    daemon.state.threads["p"] = [message(0)];
    const ask = approval("r1", T0 + 5_000);
    daemon.approvals = [ask];
    render(OrcThread);
    const card = findChatApprovalCard(document, ask);
    expect(card).toBe(within(screen.getByTestId("orc-stream")).getByTestId("approval-card"));
  });

  it("scrolls the thread to a card whose row is not mounted, then focuses it", async () => {
    Element.prototype.scrollIntoView ??= () => {};
    // The ask happened before 80 later messages: the stream opens at the tail, without its row.
    daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i, T0 + 10_000 + i));
    vi.useFakeTimers();
    mockLayout(true);
    const ask = approval("r1", T0);
    daemon.approvals = [ask];
    render(OrcThread);
    await settleScroll(screen.getByTestId("orc-stream"));
    expect(rowIds()).not.toContain("card:approval:turn-1/r1");
    expect(findChatApprovalCard(document, ask)).toBeNull();
    const pending = showChatApprovalCard(ask);
    await vi.advanceTimersByTimeAsync(200);
    expect(await pending).toBe(true);
    expect(rowIds()).toContain("card:approval:turn-1/r1");
    expect(document.activeElement).toBe(within(screen.getByTestId("orc-stream")).getByTestId("approval-card"));
  });
});
