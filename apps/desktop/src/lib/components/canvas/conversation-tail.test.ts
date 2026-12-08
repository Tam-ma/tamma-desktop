import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { MessageItem, RunCompletionItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcThread from "./OrcThread.svelte";

function message(index: number): MessageItem {
  return { kind: "message", role: "user", id: String(index), text: "Message " + index,
    at: index, author: "You", streaming: false };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  Object.assign(daemon.state, initialDaemonState());
});

// jsdom has no layout: read the virtualizer's real spacer height and apply its requested offsets.
function mockLayout() {
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
    return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
  });
  // Browsers clamp the offset when row measurement shrinks the spacer.
  const offsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
    return Math.min(offsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
  });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value) {
    offsets.set(this, value);
  });
  vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
  });
}

async function settleScroll(log: HTMLElement) {
  await tick();
  await vi.advanceTimersByTimeAsync(64);
  await fireEvent.scroll(log);
  await tick();
}

it("opens long conversations at the newest message and follows appends until the person scrolls up", async () => {
  vi.useFakeTimers();
  mockLayout();
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "p";
  daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i));
  render(OrcThread);
  const log = screen.getByTestId("orc-stream");
  await settleScroll(log);
  expect(log.scrollHeight).toBeGreaterThan(log.clientHeight);
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  expect(screen.getByText("Message 79")).toBeInTheDocument();
  daemon.state.threads["p"].push(message(80));
  await settleScroll(log);
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  expect(screen.getByText("Message 80")).toBeInTheDocument();

  log.scrollTop = 0;
  await fireEvent.scroll(log);
  daemon.state.threads["p"].push(message(81));
  await settleScroll(log);
  expect(log.scrollTop).toBe(0);
  expect(screen.getByText("Message 0")).toBeInTheDocument();
});

function failedRun(at: number): RunCompletionItem {
  return { kind: "completion", id: "completion-wf", workflowId: "wf", projectId: "p", verdict: "not_finished",
    checks: [{ id: "end_state", ok: false, reason: "Workflow failed before reaching its end." }],
    askedItems: [], summary: "", nextStep: { label: "Continue", action: "continue" }, at };
}

it("brings a failed workflow's card into view where it arrived, even after the person scrolled up", async () => {
  vi.useFakeTimers();
  mockLayout();
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "p";
  daemon.state.threads["p"] = Array.from({ length: 80 }, (_, i) => message(i));
  render(OrcThread);
  const log = screen.getByTestId("orc-stream");
  await settleScroll(log);

  log.scrollTop = 0;
  await fireEvent.scroll(log);
  vi.mocked(Element.prototype.scrollTo).mockClear();
  daemon.state.threads["p"].push(failedRun(80), message(81), message(82));
  await settleScroll(log);

  // The card keeps its place in time, above the two later messages, and the view moves to it.
  expect(daemon.state.threads["p"]!.at(-1)).toMatchObject({ id: "82" });
  const rows = [...log.querySelectorAll<HTMLElement>("[data-row-id]")].map((row) => row.dataset["rowId"]);
  expect(rows).toContain("completion-wf");
  expect(rows.indexOf("completion-wf")).toBeLessThan(rows.indexOf("82") === -1 ? Infinity : rows.indexOf("82"));
  expect(log.scrollTop).toBeGreaterThan(0);
  // Scrolled to the card's row (the virtualizer's scroll to an index), not pinned to the tail
  // (which sets the offset directly).
  expect(vi.mocked(Element.prototype.scrollTo)).toHaveBeenCalled();
  expect(screen.getByTestId("completion-next-step")).toHaveTextContent("Continue");
  expect(screen.getByTestId("run-completion-card")).toHaveClass("border-warn/40");
});

let storedSeq = 0;
function project(type: string, payload: Record<string, unknown>) {
  const seq = String(++storedSeq);
  const event: StoredEvent = { type, seq, payload, tags: [], event_id: "stored-" + seq, schema_version: 1,
    correlation_id: "c", recorded_at: new Date(Date.UTC(2026, 11, 6, 0, 0, storedSeq)).toISOString() };
  applyStoredEvents(daemon.state, [event], false, []);
}

async function scrolledUpAtTop(threadTail: RunCompletionItem[]) {
  vi.useFakeTimers();
  mockLayout();
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "p";
  daemon.state.threads["p"] = [...Array.from({ length: 80 }, (_, i) => message(i)), ...threadTail];
  render(OrcThread);
  const log = screen.getByTestId("orc-stream");
  await settleScroll(log);
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
  log.scrollTop = 0;
  await fireEvent.scroll(log);
  return log;
}

it("brings the card into view again when the same workflow fails again", async () => {
  const log = await scrolledUpAtTop([failedRun(80)]);
  project("WORKFLOW.RUN.RESUMED", { workflow_id: "wf", project_id: "p" });
  project("ORC.MESSAGE.APPENDED", { author: "orc", projectId: "p", text: "It is running again." });
  await settleScroll(log);
  expect(log.scrollTop).toBe(0);

  // The projection moves the later check of the same run to the end of the thread.
  project("WORKFLOW.COMPLETION.CHECKED", { workflow_id: "wf", project_id: "p", verdict: "not_finished",
    asked_items: [], checks: [{ id: "end_state", ok: false, reason: "Failed again." }],
    next_step: { label: "Continue", action: "continue" } });
  await settleScroll(log);

  expect(daemon.state.threads["p"]!.at(-1)).toMatchObject({ id: "completion-wf" });
  expect(log.scrollTop).toBe(log.scrollHeight - log.clientHeight);
});

it("does not scroll when the later of two waiting cards stops waiting", async () => {
  const other = { ...failedRun(79), id: "completion-other", workflowId: "other" };
  const log = await scrolledUpAtTop([other, failedRun(80)]);
  project("WORKFLOW.RUN.STARTED", { workflow_id: "wf", project_id: "p" });
  await settleScroll(log);

  const rows = daemon.state.threads["p"]!;
  expect(rows.find((row) => row.id === "completion-wf")).toMatchObject({ closed: true });
  expect(log.scrollTop).toBe(0);
});
