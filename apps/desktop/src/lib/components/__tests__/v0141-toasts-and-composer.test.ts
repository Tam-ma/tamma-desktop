/**
 * Regression tests for v0.1.41 UI fixes:
 * 1. Suppress no-op autonomy policy toasts (75 -> 75) & render all toasts in one
 *    in-flow, non-overlapping stack above StatusBar.
 * 2. Deduplicate doubled provider/account prefixes in limit notices.
 * 3. Size VirtualStream bottom padding dynamically to match Composer height.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { flushSync, tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { announcer } from "../../a11y/announcer.svelte";
import { handleEffect } from "../../app-effects";
import { i18n } from "../../i18n/i18n.svelte";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, recordPolicyChange, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import OrcThread from "../canvas/OrcThread.svelte";

function makeMessage(index: number): MessageItem {
  return {
    kind: "message",
    role: index % 2 === 0 ? "user" : "orc",
    id: `msg-${index}`,
    text: `Conversation message ${index}`,
    at: 1_700_000_000_000 + index * 1000,
    author: index % 2 === 0 ? "You" : "Tamma",
    streaming: false,
  };
}

let eventSeq = 0;
function storedEv(type: string, payload: Record<string, unknown>): StoredEvent {
  eventSeq += 1;
  return {
    seq: String(eventSeq),
    event_id: `v0141-${eventSeq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-12-01T10:00:00Z",
    correlation_id: `corr-${eventSeq}`,
    payload,
    tags: [],
  };
}

async function renderApp() {
  const rendered = render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  return rendered;
}

describe("v0.1.41 UI fixes — toasts, provider notice dedup, composer clearance", () => {
  beforeEach(() => {
    eventSeq = 0;
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.notice = null;
    ui.policyToast = null;
    ui.closeView();
    i18n.setLocale("en");
    announcer.reset();
    announcer.setVerbosity("standard");
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    ui.notice = null;
    ui.policyToast = null;
    Object.assign(daemon.state, initialDaemonState());
  });

  it("1a: suppresses no-op autonomy changes (75 -> 75) in reducer and app-effects, while showing genuine changes (75 -> 90)", async () => {
    // Reducer guard: unchanged old === new records history/autonomy but emits no policy effect.
    const state = initialDaemonState();
    const effects: Effect[] = [];
    recordPolicyChange(
      state,
      { id: "noop-1", at: 1000, old: 75, new: 75, surface: "cli", actor: "cli" },
      effects,
    );
    expect(state.autonomy).toBe(75);
    expect(state.policyHistory).toHaveLength(1);
    expect(effects).toEqual([]);

    // Effect handler guard: direct no-op policy effect does not announce or set ui.policyToast.
    await renderApp();
    expect(daemon.state.projects.some((p) => p.status === "running" || p.status === "waiting_decision")).toBe(true);
    announcer.reset();
    handleEffect(
      { type: "policy", change: { id: "noop-2", at: 1001, old: 75, new: 75, surface: "cli", actor: "cli" } },
      daemon,
      ui,
    );
    flushSync();
    expect(ui.policyToast).toBeNull();
    expect(screen.queryByTestId("policy-toast")).toBeNull();
    expect(screen.queryByTestId("toast-stack")).toBeNull();
    expect(announcer.polite).toBe("");
    expect(announcer.assertive).toBe("");

    // Genuine 75 -> 90 change with a running workflow shows the policy toast inside [data-testid="toast-stack"].
    handleEffect(
      { type: "policy", change: { id: "real-1", at: 1002, old: 75, new: 90, surface: "status-bar", actor: "you" } },
      daemon,
      ui,
    );
    const stack = await screen.findByTestId("toast-stack");
    const policyToast = within(stack).getByTestId("policy-toast");
    expect(policyToast).toHaveAttribute("role", "status");
    expect(policyToast).toHaveTextContent("75");
    expect(policyToast).toHaveTextContent("90");

    // Dismissing works via policy-toast-dismiss.
    await userEvent.click(within(policyToast).getByTestId("policy-toast-dismiss"));
    await waitFor(() => expect(screen.queryByTestId("policy-toast")).toBeNull());
  });

  it("1b: renders policyToast and notice inside one in-flow toast-stack between PaneGroup and StatusBar without fixed/absolute overlap", async () => {
    await renderApp();

    const actionRun = vi.fn();
    ui.policyToast = {
      change: { id: "c-1", at: 2000, old: 75, new: 90, surface: "desktop", actor: "you" },
      workflows: ["Payments API"],
    };
    ui.notice = {
      level: "error",
      message: "claude-Hamza is out until Tue 23:39",
      action: { label: "Open Limits", run: actionRun },
    };

    const stack = await screen.findByTestId("toast-stack");
    const policyToast = within(stack).getByTestId("policy-toast");
    const noticeToast = within(stack).getByTestId("notice-toast");
    const statusBar = screen.getByTestId("status-bar");
    const appShell = screen.getByTestId("app-shell");

    // Neither the stack nor either toast uses fixed or absolute positioning.
    for (const el of [stack, policyToast, noticeToast]) {
      expect(el.className).not.toMatch(/\b(fixed|absolute)\b/);
    }
    expect(stack.className).toMatch(/\bshrink-0\b/);

    // Policy toast is no longer rendered inside StatusBar.
    expect(within(statusBar).queryByTestId("policy-toast")).toBeNull();

    // DOM order inside app-shell: main PaneGroup wrapper -> toast-stack -> footer (StatusBar).
    const directChildren = Array.from(appShell.children);
    const mainIdx = directChildren.findIndex((el) => el.contains(screen.getByTestId("orc-stream")));
    const stackIdx = directChildren.indexOf(stack);
    const statusIdx = directChildren.indexOf(statusBar);
    expect(mainIdx).toBeGreaterThanOrEqual(0);
    expect(stackIdx).toBe(mainIdx + 1);
    expect(statusIdx).toBe(stackIdx + 1);

    // Roles and interactive action / dismiss controls are preserved.
    expect(policyToast).toHaveAttribute("role", "status");
    expect(noticeToast).toHaveAttribute("role", "alert");
    const noticeAction = within(noticeToast).getByTestId("notice-action");
    expect(noticeAction).toHaveTextContent("Open Limits");
    await userEvent.click(noticeAction);
    expect(actionRun).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(screen.queryByTestId("notice-toast")).toBeNull());
  });

  it("2: deduplicates doubled provider/account names in PROVIDER.LIMIT.NOTICE while keeping distinct names intact", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [], true, []);
    const fx: Effect[] = [];
    const resets = new Date(2026, 11, 1, 23, 39).getTime();

    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "a1", provider: "claude", account: "claude-Hamza", notice: "out", resetsAt: resets })],
      false,
      fx,
    );
    const first = fx.filter((e) => e.type === "notice").at(-1);
    expect(first?.type === "notice" && first.message).toMatch(/^claude-Hamza is out until \w{3} 23:39$/);
    expect(first?.type === "notice" && first.message).not.toContain("claude claude-Hamza");

    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "a2", provider: "GLM", account: "Work", notice: "out", resetsAt: resets })],
      false,
      fx,
    );
    const second = fx.filter((e) => e.type === "notice").at(-1);
    expect(second?.type === "notice" && second.message).toMatch(/^GLM Work is out until \w{3} 23:39$/);

    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "a3", provider: "claude", account: "Claude", notice: "out", resetsAt: resets })],
      false,
      fx,
    );
    const third = fx.filter((e) => e.type === "notice").at(-1);
    expect(third?.type === "notice" && third.message).toMatch(/^Claude is out until \w{3} 23:39$/);
  });

  it("3: OrcThread tracks composer height via ResizeObserver and updates VirtualStream bottomPadding dynamically", async () => {
    vi.useFakeTimers();

    const observers = new Map<Element, ResizeObserverCallback>();
    class MockResizeObserver {
      private cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) {
        this.cb = cb;
      }
      observe(el: Element) {
        observers.set(el, this.cb);
      }
      unobserve(el: Element) {
        observers.delete(el);
      }
      disconnect() {
        for (const [el, cb] of [...observers.entries()]) {
          if (cb === this.cb) observers.delete(el);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    let mockClientHeight = 400;
    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "orc-stream" ? mockClientHeight : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    const scrollOffsets = new WeakMap<Element, number>();
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
    });
    vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
      if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
    });

    Object.assign(daemon.state, initialDaemonState());
    daemon.state.activeProjectId = "p1";
    daemon.state.threads["p1"] = Array.from({ length: 40 }, (_, i) => makeMessage(i));

    render(OrcThread);
    flushSync();

    const stream = screen.getByTestId("orc-stream");
    const composerWrap = screen.getByTestId("composer-container");
    const spacer = stream.firstElementChild as HTMLDivElement;

    // Fallback >= 96px when jsdom reports 0 height, and no redundant hardcoded pb-6 class.
    expect(Number(stream.getAttribute("data-bottom-padding"))).toBeGreaterThanOrEqual(96);
    expect(stream.className).not.toMatch(/\bpb-6\b/);

    async function settle() {
      await tick();
      await vi.advanceTimersByTimeAsync(64);
      await fireEvent.scroll(stream);
      await tick();
    }
    await settle();

    const initialPadding = Number(stream.getAttribute("data-bottom-padding"));
    const initialSpacerHeight = parseFloat(spacer.style.height);
    expect(screen.getByText("Conversation message 39")).toBeInTheDocument();
    expect(stream.scrollTop).toBe(stream.scrollHeight - stream.clientHeight);

    // Simulate composer growing (e.g., multiline input or usage limits card opening) from 96 -> 220px.
    const composerCb = observers.get(composerWrap);
    expect(composerCb).toBeDefined();
    mockClientHeight = 276;
    composerCb!(
      [
        {
          target: composerWrap,
          contentRect: { height: 220 } as DOMRectReadOnly,
          borderBoxSize: [{ blockSize: 220, inlineSize: 600 }] as unknown as ReadonlyArray<ResizeObserverSize>,
          contentBoxSize: [{ blockSize: 220, inlineSize: 600 }] as unknown as ReadonlyArray<ResizeObserverSize>,
          devicePixelContentBoxSize: [],
        },
      ],
      {} as ResizeObserver,
    );
    flushSync();
    await settle();

    expect(stream.getAttribute("data-bottom-padding")).toBe("220");
    // Spacer height increases by exact composer height delta (no double-padding).
    expect(parseFloat(spacer.style.height)).toBe(initialSpacerHeight + (220 - initialPadding));
    // Stream stays cleanly pinned to the bottom with the last item visible.
    expect(stream.scrollTop).toBe(stream.scrollHeight - stream.clientHeight);
    expect(screen.getByText("Conversation message 39")).toBeInTheDocument();
  });

  it("4 (Symptom A): manual scroll to the end stays at the end without snapping back, and no programmatic scroll runs after a user scroll until a new message arrives at tail", async () => {
    vi.useFakeTimers();

    const mockClientHeight = 400;
    const scrollWrites: number[] = [];
    const scrollOffsets = new WeakMap<Element, number>();

    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "orc-stream" ? mockClientHeight : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      if (this.getAttribute("data-testid") === "orc-stream") scrollWrites.push(value);
      scrollOffsets.set(this, value);
    });
    const scrollToSpy = vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
      const top = typeof opts === "object" && opts?.top !== undefined ? opts.top : undefined;
      if (top !== undefined) this.scrollTop = top;
    });

    Object.assign(daemon.state, initialDaemonState());
    daemon.state.activeProjectId = "p1";
    daemon.state.threads["p1"] = Array.from({ length: 30 }, (_, i) => makeMessage(i));

    render(OrcThread);
    flushSync();

    const stream = screen.getByTestId("orc-stream");
    const settle = async () => {
      await tick();
      await vi.advanceTimersByTimeAsync(80);
      await tick();
    };
    await settle();

    // User scrolls up to read history.
    scrollOffsets.set(stream, 200);
    await fireEvent.scroll(stream);
    await settle();
    expect(stream.scrollTop).toBe(200);

    // User manually scrolls all the way to the end to see the bottom of the last item above the composer.
    const maxScrollTop = Math.max(0, stream.scrollHeight - stream.clientHeight);
    expect(maxScrollTop).toBeGreaterThan(0);
    scrollOffsets.set(stream, maxScrollTop);
    await fireEvent.scroll(stream);

    // Clear counters right after the manual scroll.
    scrollWrites.length = 0;
    scrollToSpy.mockClear();

    // Advance several animation frames and trigger an unrelated state rerender (same item count).
    await settle();
    daemon.state.threads["p1"] = [...daemon.state.threads["p1"]!];
    flushSync();
    await settle();

    // Scroll MUST stay at the exact end (never snap back upward) and NO programmatic scroll may run.
    expect(stream.scrollTop).toBe(maxScrollTop);
    expect(scrollWrites).toEqual([]);
    expect(scrollToSpy).not.toHaveBeenCalled();

    // Last item sits fully above the composer clearance (paddingEnd = composerHeight >= 96px).
    const pad = Number(stream.getAttribute("data-bottom-padding"));
    expect(pad).toBeGreaterThanOrEqual(96);
    expect(screen.getByText("Conversation message 29")).toBeInTheDocument();

    // When a NEW message arrives while the reader is at the tail, the stream follows it to the new end.
    daemon.state.threads["p1"] = [...daemon.state.threads["p1"]!, makeMessage(30)];
    flushSync();
    await settle();
    const nextMaxScrollTop = Math.max(0, stream.scrollHeight - stream.clientHeight);
    expect(nextMaxScrollTop).toBeGreaterThan(maxScrollTop);
    expect(stream.scrollTop).toBe(nextMaxScrollTop);
    expect(screen.getByText("Conversation message 30")).toBeInTheDocument();
  });

  it("5 (Symptom B): suppresses replayed policy/limit toasts on reset and deduplicates live PROVIDER.LIMIT.NOTICE per account per limit window", () => {
    const state = initialDaemonState();
    const resets = new Date(2026, 11, 1, 14, 59).getTime();

    // Historical replay (reset = true) must update state but NEVER emit toast effects.
    const replayFx: Effect[] = [];
    applyStoredEvents(
      state,
      [
        storedEv("POLICY.AUTONOMY.CHANGED", { value: 75, previous: 75, surface: "cli", policyGeneration: 2 }),
        storedEv("POLICY.AUTONOMY.CHANGED", { value: 90, previous: 75, surface: "cli", policyGeneration: 3 }),
        storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets }),
      ],
      true,
      replayFx,
    );
    expect(state.autonomy).toBe(90);
    expect(state.accounts.find((a) => a.id === "claude-hamza")?.status).toBe("exhausted");
    expect(replayFx.filter((e) => e.type === "notice" || e.type === "policy")).toEqual([]);

    // Live re-delivery of the SAME account + limit window right after replay is deduplicated.
    const dupFx: Effect[] = [];
    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets })],
      false,
      dupFx,
    );
    expect(dupFx.filter((e) => e.type === "notice")).toEqual([]);

    // A genuinely NEW limit window (different resetsAt) notifies once, and a second duplicate is suppressed.
    const nextResets = resets + 5 * 3600 * 1000;
    const liveFx: Effect[] = [];
    applyStoredEvents(
      state,
      [
        storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: nextResets }),
        storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: nextResets }),
      ],
      false,
      liveFx,
    );
    const liveNotices = liveFx.filter((e) => e.type === "notice");
    expect(liveNotices).toHaveLength(1);
    expect(liveNotices[0]!.type === "notice" && liveNotices[0]!.message).toMatch(/^claude-Hamza is out until /);

    // Recovery ("back") clears the seen window so a future outage on that account notifies again.
    const backFx: Effect[] = [];
    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "back" })],
      false,
      backFx,
    );
    expect(backFx.filter((e) => e.type === "notice")).toHaveLength(1);

    const againFx: Effect[] = [];
    applyStoredEvents(
      state,
      [storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: nextResets })],
      false,
      againFx,
    );
    expect(againFx.filter((e) => e.type === "notice")).toHaveLength(1);
  });
});
