/**
 * Regression tests for v0.1.41 UI fixes:
 * 1. Suppress no-op autonomy policy toasts (75 -> 75) & render all toasts in one
 *    in-flow, non-overlapping stack above StatusBar.
 * 2. Deduplicate doubled provider/account prefixes in limit notices.
 * 3. Size VirtualStream bottom padding dynamically to match Composer height.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { createRawSnippet, flushSync, tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { announcer } from "../../a11y/announcer.svelte";
import { handleEffect } from "../../app-effects";
import { i18n } from "../../i18n/i18n.svelte";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { applyBatch, initialDaemonState, recordPolicyChange, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import OrcThread from "../canvas/OrcThread.svelte";
import VirtualStream from "../primitives/VirtualStream.svelte";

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

    let mockClientHeight = 600;
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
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
    // Viewport shrinks 600 -> 476px; effectiveBottomPadding is bounded to <= 40% of viewport (190px).
    const composerCb = observers.get(composerWrap);
    expect(composerCb).toBeDefined();
    mockClientHeight = 476;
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

    const expectedCappedPad = Math.min(220, Math.floor(476 * 0.4));
    expect(stream.getAttribute("data-bottom-padding")).toBe(String(expectedCappedPad));
    // Spacer height increases by exact bounded padding delta (no double-padding).
    expect(parseFloat(spacer.style.height)).toBe(initialSpacerHeight + (expectedCappedPad - initialPadding));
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

  it("6 (Finding 1): 150-row stream keeps following tail when last row grows +300px after initial pin, manual scroll to exact end, and Jump to latest", async () => {
    vi.useFakeTimers();

    type Row = { id: string; text: string };
    const row = createRawSnippet<[Row]>((item) => ({
      render: () => `<p class="row">${item().text}</p>`,
    }));
    const items: Row[] = Array.from({ length: 150 }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));
    const rowHeights = new Map<string, number>();
    for (const item of items) rowHeights.set(item.id, 52);

    const observers = new Map<Element, ResizeObserverCallback[]>();
    class MockResizeObserver {
      private cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) {
        this.cb = cb;
      }
      observe(el: Element) {
        const list = observers.get(el) ?? [];
        list.push(this.cb);
        observers.set(el, list);
      }
      unobserve(el: Element) {
        const list = observers.get(el);
        if (!list) return;
        const next = list.filter((fn) => fn !== this.cb);
        if (next.length) observers.set(el, next);
        else observers.delete(el);
      }
      disconnect() {
        for (const [el, list] of [...observers.entries()]) {
          const next = list.filter((fn) => fn !== this.cb);
          if (next.length) observers.set(el, next);
          else observers.delete(el);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    const viewportH = 400;
    const scrollWrites: number[] = [];
    const scrollOffsets = new WeakMap<Element, number>();
    const pendingScrollTimers: ReturnType<typeof setTimeout>[] = [];

    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "stream-f1" ? viewportH : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const id = this.getAttribute("data-row-id");
      const h = id ? (rowHeights.get(id) ?? 52) : 0;
      return { width: 600, height: h, top: 0, left: 0, right: 600, bottom: h, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    });
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
      if (this.getAttribute("data-testid") === "stream-f1") {
        scrollWrites.push(value);
        // Simulate real browser async scroll event arriving in a macrotask AFTER microtasks flush.
        pendingScrollTimers.push(setTimeout(() => {
          void fireEvent.scroll(this);
        }, 4));
      }
    });
    const scrollToSpy = vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
      if (typeof opts === "object" && opts?.top !== undefined) this.scrollTop = opts.top;
    });

    const { container } = render(VirtualStream<Row>, {
      props: { items, row, label: "stream", followTail: true, estimateSize: 52, bottomPadding: 40, testId: "stream-f1" },
    });
    flushSync();

    const scroller = screen.getByTestId("stream-f1");
    const settle = async () => {
      for (let i = 0; i < 4; i++) {
        await tick();
        await vi.advanceTimersByTimeAsync(24);
        flushSync();
      }
    };
    const growLastRow = async (delta: number) => {
      const nextHeight = (rowHeights.get("r149") ?? 52) + delta;
      rowHeights.set("r149", nextHeight);
      const lastRowEl = container.querySelector('[data-row-id="r149"]') as HTMLElement | null;
      expect(lastRowEl).not.toBeNull();
      for (const cb of observers.get(lastRowEl!) ?? []) {
        cb(
          [
            {
              target: lastRowEl!,
              contentRect: { height: nextHeight } as DOMRectReadOnly,
              borderBoxSize: [{ blockSize: nextHeight, inlineSize: 600 }] as unknown as ReadonlyArray<ResizeObserverSize>,
              contentBoxSize: [{ blockSize: nextHeight, inlineSize: 600 }] as unknown as ReadonlyArray<ResizeObserverSize>,
              devicePixelContentBoxSize: [],
            },
          ],
          {} as ResizeObserver,
        );
      }
      await settle();
    };

    // (a) Initial pin + async browser scroll event: growing row 149 by +300px without adding rows keeps tail pinned.
    await settle();
    const initialMax = scroller.scrollHeight - scroller.clientHeight;
    expect(scroller.scrollTop).toBe(initialMax);
    await growLastRow(300);
    expect(scroller.scrollHeight - scroller.clientHeight).toBe(initialMax + 300);
    expect(scroller.scrollTop).toBe(scroller.scrollHeight - scroller.clientHeight);

    // (b) Manual scroll up then manual scroll to exact end:
    //     - Zero programmatic scrolls if nothing grows/appends
    //     - Growing row 149 by +300px resumes tail-following cleanly.
    scrollOffsets.set(scroller, 200);
    await fireEvent.scroll(scroller);
    await settle();
    expect(scroller.scrollTop).toBe(200);

    const exactEnd = scroller.scrollHeight - scroller.clientHeight;
    scrollOffsets.set(scroller, exactEnd);
    await fireEvent.scroll(scroller);
    scrollWrites.length = 0;
    scrollToSpy.mockClear();
    await settle();
    expect(scroller.scrollTop).toBe(exactEnd);
    expect(scrollWrites).toEqual([]);
    expect(scrollToSpy).not.toHaveBeenCalled();

    await growLastRow(300);
    expect(scroller.scrollHeight - scroller.clientHeight).toBe(exactEnd + 300);
    expect(scroller.scrollTop).toBe(scroller.scrollHeight - scroller.clientHeight);

    // (c) Scroll up, click Jump to latest (in-flow footer bar), async scroll fires, then growing row 149 by +300px stays pinned.
    scrollOffsets.set(scroller, 300);
    await fireEvent.scroll(scroller);
    await settle();
    const jumpBar = screen.getByTestId("virtual-stream-jump-latest-bar");
    const jumpBtn = screen.getByTestId("virtual-stream-jump-latest");
    expect(jumpBar.className).not.toMatch(/\b(fixed|absolute)\b/);
    expect(jumpBtn.className).not.toMatch(/\b(fixed|absolute)\b/);
    expect(jumpBar.className).toMatch(/\bshrink-0\b/);
    await fireEvent.click(jumpBtn);
    await settle();
    const afterJumpMax = scroller.scrollHeight - scroller.clientHeight;
    expect(scroller.scrollTop).toBe(afterJumpMax);
    expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();

    await growLastRow(300);
    expect(scroller.scrollHeight - scroller.clientHeight).toBe(afterJumpMax + 300);
    expect(scroller.scrollTop).toBe(scroller.scrollHeight - scroller.clientHeight);

    for (const t of pendingScrollTimers) clearTimeout(t);
  });

  it("7 (Finding 2): scrolling up 30px and shrinking viewport by 50px preserves reader scroll position", async () => {
    vi.useFakeTimers();

    type Row = { id: string; text: string };
    const row = createRawSnippet<[Row]>((item) => ({
      render: () => `<p class="row">${item().text}</p>`,
    }));
    const items: Row[] = Array.from({ length: 40 }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));

    const observers = new Map<Element, ResizeObserverCallback[]>();
    class MockResizeObserver {
      private cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) {
        this.cb = cb;
      }
      observe(el: Element) {
        const list = observers.get(el) ?? [];
        list.push(this.cb);
        observers.set(el, list);
      }
      unobserve(el: Element) {
        const list = observers.get(el);
        if (!list) return;
        const next = list.filter((fn) => fn !== this.cb);
        if (next.length) observers.set(el, next);
        else observers.delete(el);
      }
      disconnect() {
        for (const [el, list] of [...observers.entries()]) {
          const next = list.filter((fn) => fn !== this.cb);
          if (next.length) observers.set(el, next);
          else observers.delete(el);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    let viewportH = 400;
    const scrollOffsets = new WeakMap<Element, number>();
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "stream-f2" ? viewportH : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
    });

    const { rerender } = render(VirtualStream<Row>, {
      props: { items, row, label: "stream", followTail: true, estimateSize: 52, bottomPadding: 40, testId: "stream-f2" },
    });
    flushSync();

    const scroller = screen.getByTestId("stream-f2");
    const settle = async () => {
      await tick();
      await vi.advanceTimersByTimeAsync(64);
      flushSync();
    };
    await settle();
    const initialMax = scroller.scrollHeight - scroller.clientHeight;
    expect(scroller.scrollTop).toBe(initialMax);

    // Reader deliberately scrolls up 30px (inside the 48px BOTTOM_SLOP_PX).
    const readerPos = initialMax - 30;
    scrollOffsets.set(scroller, readerPos);
    await fireEvent.scroll(scroller);
    await settle();
    expect(scroller.scrollTop).toBe(readerPos);

    // Viewport shrinks by 50px (e.g. composer grows or dock opens) and bottomPadding grows.
    viewportH = 350;
    for (const cb of observers.get(scroller) ?? []) {
      cb([], {} as ResizeObserver);
    }
    await rerender({ bottomPadding: 90 });
    await fireEvent.scroll(scroller);
    await settle();

    // Must preserve the reader's scroll position and NEVER jump to the new end.
    expect(scroller.scrollTop).toBe(readerPos);
    expect(scroller.scrollTop).toBeLessThan(scroller.scrollHeight - scroller.clientHeight);
  });

  it("8 (Finding 3): scrollToId across 150 variable-height rows completes reconciliation and lands target row inside viewport", async () => {
    vi.useFakeTimers();

    type Row = { id: string; text: string };
    const row = createRawSnippet<[Row]>((item) => ({
      render: () => `<p class="row">${item().text}</p>`,
    }));
    const items: Row[] = Array.from({ length: 150 }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));
    const heights = items.map((_, i) => [40, 140, 220, 80, 180][i % 5]!);
    const heightById = new Map<string, number>(items.map((item, i) => [item.id, heights[i]!]));

    const viewportH = 400;
    const scrollOffsets = new WeakMap<Element, number>();
    const timers: ReturnType<typeof setTimeout>[] = [];

    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "stream-f3" ? viewportH : 0;
    });
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      if (this.getAttribute("data-testid") === "stream-f3") return viewportH;
      const id = this.getAttribute("data-row-id");
      return id ? (heightById.get(id) ?? 52) : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const id = this.getAttribute("data-row-id");
      const h = id ? (heightById.get(id) ?? 52) : 0;
      return { width: 600, height: h, top: 0, left: 0, right: 600, bottom: h, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    });
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
      if (this.getAttribute("data-testid") === "stream-f3") {
        // Dispatch scroll event just like a real browser does on virtualizer.scrollToIndex writes.
        timers.push(setTimeout(() => {
          void fireEvent.scroll(this);
        }, 1));
      }
    });
    vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
      if (typeof opts === "object" && opts?.top !== undefined) this.scrollTop = opts.top;
    });

    const onScrolled = vi.fn();
    const { container, rerender } = render(VirtualStream<Row>, {
      props: {
        items,
        row,
        label: "stream",
        followTail: true,
        estimateSize: 52,
        bottomPadding: 40,
        scrollToId: null as string | null,
        onScrolled,
        testId: "stream-f3",
      },
    });
    flushSync();

    const scroller = screen.getByTestId("stream-f3");
    const settle = async (steps = 12) => {
      for (let i = 0; i < steps; i++) {
        await tick();
        await vi.advanceTimersByTimeAsync(20);
        flushSync();
      }
    };
    await settle(4);

    // Jump to variable-height target row r85.
    await rerender({ scrollToId: "r85" });
    flushSync();
    expect(onScrolled).toHaveBeenCalledTimes(1);
    await rerender({ scrollToId: null });
    await settle(16);

    const targetEl = container.querySelector('[data-row-id="r85"]') as HTMLElement | null;
    expect(targetEl).not.toBeNull();

    // Compute the rendered row's actual Y position inside the scroller (wrapper translateY + sibling heights).
    const translateWrapper = (scroller.firstElementChild as HTMLElement).firstElementChild as HTMLElement;
    const match = /translateY\(([-\d.]+)px\)/.exec(translateWrapper.style.transform);
    const wrapperY = match ? Number(match[1]) : 0;
    let targetTop = wrapperY;
    for (const child of Array.from(translateWrapper.children)) {
      if (child.getAttribute("data-row-id") === "r85") break;
      const cid = child.getAttribute("data-row-id") ?? "";
      targetTop += heightById.get(cid) ?? 52;
    }
    const targetHeight = heightById.get("r85")!;
    expect(targetTop).toBeGreaterThanOrEqual(scroller.scrollTop - 2);
    expect(targetTop + targetHeight).toBeLessThanOrEqual(scroller.scrollTop + scroller.clientHeight + 2);

    for (const t of timers) clearTimeout(t);
  });

  it("9 (Finding 4): small viewport (220px) with tall composer (220px) bounds bottomPadding so last row remains fully visible inside viewport", async () => {
    vi.useFakeTimers();

    const observers = new Map<Element, ResizeObserverCallback[]>();
    class MockResizeObserver {
      private cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) {
        this.cb = cb;
      }
      observe(el: Element) {
        const list = observers.get(el) ?? [];
        list.push(this.cb);
        observers.set(el, list);
      }
      unobserve(el: Element) {
        const list = observers.get(el);
        if (!list) return;
        const next = list.filter((fn) => fn !== this.cb);
        if (next.length) observers.set(el, next);
        else observers.delete(el);
      }
      disconnect() {
        for (const [el, list] of [...observers.entries()]) {
          const next = list.filter((fn) => fn !== this.cb);
          if (next.length) observers.set(el, next);
          else observers.delete(el);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    const mockClientHeight = 220;
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "orc-stream" ? mockClientHeight : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (this.hasAttribute("data-row-id")) {
        return { width: 600, height: 52, top: 0, left: 0, right: 600, bottom: 52, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
      }
      return { width: 600, height: 0, top: 0, left: 0, right: 600, bottom: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    });
    const scrollOffsets = new WeakMap<Element, number>();
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
    });

    Object.assign(daemon.state, initialDaemonState());
    daemon.state.activeProjectId = "p1";
    daemon.state.threads["p1"] = Array.from({ length: 30 }, (_, i) => makeMessage(i));

    render(OrcThread);
    flushSync();

    const stream = screen.getByTestId("orc-stream");
    const composerWrap = screen.getByTestId("composer-container");

    // Composer grows to 220px (same height as the entire 220px scroll viewport).
    for (const cb of observers.get(composerWrap) ?? []) {
      cb(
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
    }
    flushSync();
    await tick();
    await vi.advanceTimersByTimeAsync(80);
    await fireEvent.scroll(stream);
    await tick();

    const effectivePad = Number(stream.getAttribute("data-bottom-padding"));
    expect(effectivePad).toBe(Math.floor(220 * 0.4));
    expect(effectivePad).toBeLessThan(220);

    // Last row (index 29, 52px tall) sits cleanly inside [scrollTop, scrollTop + clientHeight].
    const lastRowEnd = stream.scrollHeight - effectivePad;
    const lastRowStart = lastRowEnd - 52;
    expect(lastRowStart).toBeGreaterThanOrEqual(stream.scrollTop);
    expect(lastRowEnd).toBeLessThanOrEqual(stream.scrollTop + stream.clientHeight);
    expect(screen.getByText("Conversation message 29")).toBeInTheDocument();
  });

  it("10 (Finding 5): multi-page replay via applyBatch suppresses toasts on page 2+ while hydrating state cleanly", () => {
    const state = initialDaemonState();
    const resets = new Date(2026, 11, 1, 14, 59).getTime();

    // Page 1: reset=true, replay=true
    const page1Fx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: true,
        replay: true,
        highWater: "1",
        events: [
          storedEv("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "App" }),
        ],
      },
    ]);
    expect(page1Fx.filter((e) => e.type === "notice" || e.type === "policy" || e.type === "announce")).toEqual([]);
    expect(state.projects.some((p) => p.id === "p1")).toBe(true);

    // Page 2: reset=false, replay=true — MUST NOT reset p1 AND MUST suppress historical toasts/transient effects.
    const page2Fx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: true,
        highWater: "4",
        events: [
          storedEv("POLICY.AUTONOMY.CHANGED", { value: 90, previous: 75, surface: "cli", policyGeneration: 2 }),
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets }),
          storedEv("PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED", { instance_id: "claude-hamza", work_roles: ["developer"] }),
        ],
      },
    ]);
    expect(state.projects.some((p) => p.id === "p1")).toBe(true);
    expect(state.autonomy).toBe(90);
    expect(state.accounts.find((a) => a.id === "claude-hamza")?.status).toBe("exhausted");
    expect(
      page2Fx.filter((e) =>
        e.type === "notice" ||
        e.type === "policy" ||
        e.type === "announce" ||
        e.type === "roles.appended" ||
        e.type === "limits.read" ||
        e.type === "limits.check",
      ),
    ).toEqual([]);

    // Live delta after replay (reset=false, replay=false) still fires genuine policy toasts.
    const liveFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: false,
        highWater: "5",
        events: [
          storedEv("POLICY.AUTONOMY.CHANGED", { value: 95, previous: 90, surface: "desktop", policyGeneration: 3 }),
        ],
      },
    ]);
    expect(state.autonomy).toBe(95);
    expect(liveFx.filter((e) => e.type === "policy")).toHaveLength(1);
  });

  it("11 (Finding 6): deduplicates limit notices across multiple windows (5h + weekly) and unnamed -> named transitions", () => {
    const state = initialDaemonState();
    const resets5h = new Date(2026, 11, 1, 14, 59).getTime();
    const resetsWeekly = new Date(2026, 11, 6, 14, 59).getTime();

    // Multi-window replay: 5h followed by weekly on the same account remembers BOTH windows.
    const replayFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: true,
        replay: true,
        highWater: "2",
        events: [
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets5h }),
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "weekly", resetsAt: resetsWeekly }),
        ],
      },
    ]);
    expect(replayFx.filter((e) => e.type === "notice")).toEqual([]);

    // Live re-delivery of 5h (the earlier window) AND weekly are BOTH suppressed.
    const dupMultiFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: false,
        highWater: "4",
        events: [
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets5h }),
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "weekly", resetsAt: resetsWeekly }),
        ],
      },
    ]);
    expect(dupMultiFx.filter((e) => e.type === "notice")).toEqual([]);

    // Recovery ("back") clears all seen windows for that account.
    const backFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: false,
        highWater: "5",
        events: [
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "back" }),
        ],
      },
    ]);
    expect(backFx.filter((e) => e.type === "notice")).toHaveLength(1);

    // Unnamed ("any") -> named ("5h") transition is treated as the SAME outage (matches hub.rs:1836).
    const unnamedThenNamedFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: false,
        highWater: "8",
        events: [
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out" }),
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets5h }),
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out", windowId: "5h", resetsAt: resets5h }),
        ],
      },
    ]);
    expect(unnamedThenNamedFx.filter((e) => e.type === "notice")).toHaveLength(1);

    // Subsequent unnamed reading while "5h" is already recorded also stays suppressed.
    const namedThenUnnamedFx = applyBatch(state, [
      {
        kind: "tammad.events",
        reset: false,
        replay: false,
        highWater: "9",
        events: [
          storedEv("PROVIDER.LIMIT.NOTICE", { accountId: "claude-hamza", provider: "claude", account: "claude-Hamza", notice: "out" }),
        ],
      },
    ]);
    expect(namedThenUnnamedFx.filter((e) => e.type === "notice")).toEqual([]);
  });
});
