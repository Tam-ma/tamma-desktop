<!--
  Mandatory virtualized stream (anti-leak rule #2). Only the visible window
  (+ overscan) is mounted — ~40–60 DOM rows regardless of history length —
  and rows are keyed by item id so streaming updates never remount siblings.
-->
<script lang="ts" generics="T extends { id: string }">
  import type { Snippet } from "svelte";
  import { tick, untrack } from "svelte";
  import { createVirtualizer } from "@tanstack/svelte-virtual";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "./Icon.svelte";

  interface Props {
    items: T[];
    row: Snippet<[T]>;
    /** Scrolls with the list but stays mounted when the virtual window moves. */
    header?: Snippet | undefined;
    label: string;
    estimateSize?: number;
    overscan?: number;
    /** Keep the view pinned to the newest row while the user is at the bottom. */
    followTail?: boolean;
    /** Extra bottom breathing room inside the stream so tail rows are never clipped. */
    bottomPadding?: number;
    class?: string;
    testId?: string;
    /** Scroll this item id into view (e.g. ⌘K task jump), then call `onScrolled`. */
    scrollToId?: string | null;
    onScrolled?: () => void;
    /** Incrementing key to re-pin scroll to the bottom (e.g. re-selecting a project). */
    resetScrollKey?: number;
    /**
     * The rows waiting on the person, with when each started to wait. A row that newly appears
     * here (or waits again, later) is brought into view: the last row by following the tail
     * again, an earlier row by scrolling to its start. When `onlyWhenAtBottom` is set, only
     * auto-scroll while the reader is already at or near the bottom, leaving history readers in
     * place with the "jump to latest" affordance. A row that stops waiting moves nothing.
     */
    waiting?: readonly { id: string; since: number; onlyWhenAtBottom?: boolean }[];
  }

  let {
    items,
    row,
    header = undefined,
    label,
    estimateSize = 56,
    overscan = 8,
    followTail = true,
    bottomPadding = 28,
    class: klass = "",
    testId = undefined,
    scrollToId = null,
    onScrolled = undefined,
    resetScrollKey = undefined,
    waiting = [],
  }: Props = $props();

  let scrollEl = $state<HTMLDivElement | null>(null);
  let viewportHeight = $state(0);
  let headerHeight = $state(0);
  const margin = $derived(header ? headerHeight : 0);
  let atBottom = $state(untrack(() => followTail));
  const BOTTOM_SLOP_PX = 48;
  const MAX_UNMEASURED_BOTTOM_PADDING = 160;
  const MAX_BOTTOM_PADDING_RATIO = 0.4;
  const SCROLL_KEYS = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);
  const effectiveBottomPadding = $derived.by(() => {
    if (!followTail) return 0;
    const requested = Math.max(0, Math.round(bottomPadding));
    const cap =
      viewportHeight > 0
        ? Math.floor(viewportHeight * MAX_BOTTOM_PADDING_RATIO)
        : MAX_UNMEASURED_BOTTOM_PADDING;
    return Math.min(requested, cap);
  });

  let programmaticScroll = false;
  let expectedProgrammaticScrollTop: number | null = null;
  let scrollToTargetIndex: number | null = null;
  let scrollToSettleRaf: number | null = null;
  let scrollToSeq = 0;
  let lastScrollTop = 0;
  let lastScrollHeight = 0;
  let lastClientHeight = 0;
  let pinRaf: number | null = null;
  let pinSeq = 0;
  let initialPinned = false;
  let prevItemCount = 0;
  let prevMargin = 0;
  let anchorScrollTop = 0;
  let prevBottomPadding = untrack(() => effectiveBottomPadding);
  let prevTotalSize = 0;
  let userScrollHold = false;

  // Stable callbacks so setOptions never invalidates @tanstack/virtual-core's measurement cache.
  const getScrollElement = () => scrollEl;
  const getEstimateSize = () => estimateSize;
  const getItemKey = (index: number) => items[index]?.id ?? index;

  const virtualizer = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    count: 0,
    getScrollElement,
    estimateSize: getEstimateSize,
    getItemKey,
    paddingEnd: untrack(() => effectiveBottomPadding),
    scrollPaddingEnd: untrack(() => effectiveBottomPadding),
  });

  function syncScrollMetrics(el: HTMLDivElement): void {
    lastScrollTop = el.scrollTop;
    lastScrollHeight = el.scrollHeight;
    lastClientHeight = el.clientHeight;
  }

  function clearScrollToWatch(): void {
    scrollToSeq += 1;
    scrollToTargetIndex = null;
    if (scrollToSettleRaf !== null) {
      cancelAnimationFrame(scrollToSettleRaf);
      scrollToSettleRaf = null;
    }
  }

  function cancelPendingPin(cancelVirtualScroll = false): void {
    pinSeq += 1;
    if (pinRaf !== null) {
      cancelAnimationFrame(pinRaf);
      pinRaf = null;
    }
    expectedProgrammaticScrollTop = null;
    if (cancelVirtualScroll) {
      clearScrollToWatch();
      untrack(() => $virtualizer).cancelScroll?.();
    }
  }

  function watchScrollToSettle(targetIndex: number): void {
    clearScrollToWatch();
    scrollToTargetIndex = targetIndex;
    const startedAt = Date.now();
    let lastOffset = scrollEl?.scrollTop ?? -1;
    let stableFrames = 0;
    const check = (): void => {
      scrollToSettleRaf = null;
      const el = scrollEl;
      if (!el || scrollToTargetIndex !== targetIndex) return;
      const v = untrack(() => $virtualizer);
      const maxTop = Math.max(0, el.scrollHeight - el.clientHeight);
      const rawTarget = v.getOffsetForIndex(targetIndex, "start")?.[0];
      const clampedTarget = rawTarget !== undefined ? Math.min(maxTop, Math.max(0, rawTarget)) : null;
      const atTarget = clampedTarget !== null && Math.abs(el.scrollTop - clampedTarget) <= 2;
      if (el.scrollTop === lastOffset && atTarget) {
        stableFrames += 1;
      } else {
        stableFrames = 0;
        lastOffset = el.scrollTop;
      }
      if (stableFrames >= 3 || Date.now() - startedAt > 2000) {
        scrollToTargetIndex = null;
        // The scroll may have moved nothing (the row was already in place, or clamped at the
        // end), so no scroll event came: settle the tail state from where the view is.
        reconcileTail(el);
        return;
      }
      scrollToSettleRaf = requestAnimationFrame(check);
    };
    scrollToSettleRaf = requestAnimationFrame(check);
  }

  /** False in an environment that lays nothing out (no heights at all). */
  function hasLayout(el: HTMLDivElement): boolean {
    return el.scrollHeight > 0 || el.clientHeight > 0;
  }

  /** Sets the tail state from the view's position, as a scroll by the person would. */
  function reconcileTail(el: HTMLDivElement): void {
    if (!hasLayout(el)) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (distanceFromBottom <= 1) {
      userScrollHold = false;
      atBottom = true;
    } else {
      userScrollHold = true;
      atBottom = distanceFromBottom < BOTTOM_SLOP_PX;
    }
    syncScrollMetrics(el);
  }

  function pinToBottomNow(): void {
    const el = scrollEl;
    if (!el || !followTail || !atBottom || items.length === 0) return;
    const v = untrack(() => $virtualizer);
    // Never call scrollToIndex(last, { align: "end" }): virtual-core's async
    // reconcileScroll targets maxOffset - paddingEnd and can snap scrollTop
    // backward over the tail item/composer clearance. Cancel any in-flight
    // virtualizer scroll and advance directly to the true scroll end.
    clearScrollToWatch();
    v.cancelScroll?.();
    const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
    if (el.scrollTop < targetTop) {
      programmaticScroll = true;
      expectedProgrammaticScrollTop = targetTop;
      el.scrollTop = targetTop;
      queueMicrotask(() => {
        programmaticScroll = false;
      });
    }
    syncScrollMetrics(el);
  }

  function schedulePinToBottom(): void {
    if (!followTail || !atBottom || items.length === 0) return;
    const seq = ++pinSeq;
    void tick().then(() => {
      if (seq !== pinSeq || !scrollEl || !followTail || !atBottom) return;
      pinToBottomNow();
      if (typeof requestAnimationFrame === "function") {
        if (pinRaf !== null) cancelAnimationFrame(pinRaf);
        pinRaf = requestAnimationFrame(() => {
          pinRaf = null;
          if (!scrollEl || !followTail || !atBottom) return;
          pinToBottomNow();
        });
      }
    });
  }

  $effect(() => {
    const count = items.length;
    const _el = scrollEl;
    const os = overscan;
    const _rawPad = bottomPadding;
    void _rawPad;
    if (_el) {
      const measuredViewport = _el.clientHeight;
      if (measuredViewport > 0 && measuredViewport !== untrack(() => viewportHeight)) {
        viewportHeight = measuredViewport;
      }
    }
    // The header lives outside the virtual rows, so their resize compensation
    // cannot anchor a reader who scrolled past it while its content was loading.
    // Leave the top of the log and anyone reading the header itself alone.
    const delta = margin - prevMargin;
    // Anchor from the reader's last own position: when the header shrinks the browser has
    // already clamped scrollTop, so adjusting the clamped value would throw a reader near the
    // end above it.
    if (_el && count && delta && anchorScrollTop > 0 && anchorScrollTop >= prevMargin) {
      _el.scrollTop = anchorScrollTop + delta;
    }
    if (_el) anchorScrollTop = _el.scrollTop;
    prevMargin = margin;
    const padEnd = effectiveBottomPadding;
    // `setOptions` re-notifies the store; reading it untracked avoids a loop.
    const v = untrack(() => $virtualizer);
    v.setOptions({
      count,
      overscan: os,
      scrollMargin: margin,
      paddingEnd: padEnd,
      scrollPaddingEnd: padEnd,
      getScrollElement,
      estimateSize: getEstimateSize,
      getItemKey,
    });
    const isInitial = !initialPinned && count > 0;
    const itemsGrew = count > prevItemCount;
    const paddingGrew = padEnd > prevBottomPadding;
    prevItemCount = count;
    prevBottomPadding = padEnd;
    if (_el && count > 0) {
      untrack(() => {
        if (isInitial) {
          initialPinned = true;
          if (followTail && atBottom) schedulePinToBottom();
        } else if (itemsGrew && followTail && atBottom) {
          userScrollHold = false;
          schedulePinToBottom();
        } else if (paddingGrew && followTail && atBottom && !userScrollHold) {
          schedulePinToBottom();
        }
      });
    }
  });

  // Declared before the scroll-to effect so it runs first: a reset that comes with a jump to a
  // row (opening a run from the sidebar re-selects the project) leaves the jump alone.
  let lastResetKey: number | undefined = untrack(() => resetScrollKey);
  $effect(() => {
    const key = resetScrollKey;
    if (key === undefined || key === lastResetKey) return;
    lastResetKey = key;
    untrack(() => {
      if (followTail && !scrollToId && scrollToTargetIndex === null) {
        atBottom = true;
        userScrollHold = false;
        schedulePinToBottom();
      }
    });
  });

  let handledScrollToId: string | null = null;
  $effect(() => {
    const target = scrollToId;
    if (!target) {
      handledScrollToId = null;
      return;
    }
    if (target === handledScrollToId) return;
    handledScrollToId = null;
    const index = items.findIndex((i) => i.id === target);
    if (index < 0) return;
    handledScrollToId = target;
    untrack(() => scrollToRow(index));
    untrack(() => onScrolled?.());
  });

  /** Scrolls row `index` to the top of the view and stops following the tail. */
  function scrollToRow(index: number): void {
    const el = scrollEl;
    const v0 = untrack(() => $virtualizer);
    // `getTotalSize()` first: it rebuilds `measurementsCache` for rows added or removed in this
    // flush (`setOptions` only records the new count), so the start read next is current.
    const totalSize = v0.getTotalSize();
    // The row's own start: `getOffsetForIndex` clamps to the DOM's current (possibly stale)
    // height, which would make a row far below look already in place.
    const start = v0.measurementsCache[index]?.start;
    if (el && hasLayout(el) && start !== undefined) {
      const maxTop = Math.max(0, Math.max(totalSize, el.scrollHeight) - el.clientHeight);
      const target = Math.min(maxTop, Math.max(0, start));
      if (Math.abs(target - el.scrollTop) <= 1) {
        // The row is already where the scroll would put it (a short thread, or a row near the
        // end of a thread at the bottom): nothing moves and no scroll event comes, so settle the
        // tail state from where the view is instead of waiting for one.
        cancelPendingPin(true);
        reconcileTail(el);
        if (atBottom && !userScrollHold) schedulePinToBottom();
        return;
      }
    }
    atBottom = false;
    userScrollHold = true;
    cancelPendingPin(true);
    watchScrollToSettle(index);
    const v = untrack(() => $virtualizer);
    const seq = scrollToSeq;
    const staleDomHeight = scrollEl !== null && scrollEl.scrollHeight < v.getTotalSize();
    v.scrollToIndex(index, { align: "start" });
    if (staleDomHeight) {
      // Wait for Svelte to flush the updated `totalSize` height to the DOM so the browser
      // does not clamp `scrollTop` to the previous (smaller) `scrollHeight`.
      void tick().then(() => {
        if (seq !== scrollToSeq) return;
        untrack(() => $virtualizer).scrollToIndex(index, { align: "start" });
      });
    }
  }

  // Rows already waiting when the stream opened are not news.
  let revealed = new Map<string, number>(untrack(() => waiting.map((w) => [w.id, w.since] as const)));
  $effect(() => {
    const now = waiting;
    let news: { id: string; since: number; onlyWhenAtBottom?: boolean } | null = null;
    for (const w of now) {
      const before = revealed.get(w.id);
      if (before !== undefined && w.since <= before) continue;
      if (!news || w.since >= news.since) news = w;
    }
    // Forget rows that stopped waiting, so waiting again is news again.
    revealed = new Map(now.map((w) => [w.id, w.since] as const));
    if (!news) return;
    const id = news.id;
    const onlyWhenAtBottom = news.onlyWhenAtBottom === true;
    untrack(() => {
      if (onlyWhenAtBottom && !atBottom) return;
      const index = items.findIndex((i) => i.id === id);
      if (index >= 0 && index < items.length - 1) scrollToRow(index);
      else jumpToLatest();
    });
  });

  const virtualRows = $derived($virtualizer.getVirtualItems());
  const totalSize = $derived($virtualizer.getTotalSize());
  const offset = $derived((virtualRows[0]?.start ?? margin) - margin);
  const visible = $derived(
    virtualRows.flatMap((r) => {
      const item = items[r.index];
      return item ? [{ index: r.index, item }] : [];
    }),
  );

  // Re-pin when streaming or async row measurements increase totalSize while following tail
  // (never after a manual user scroll until the user returns to the end, jumps to latest, or a new message arrives).
  $effect(() => {
    const size = totalSize;
    const grew = size > prevTotalSize;
    prevTotalSize = size;
    if (grew && size > 0) {
      untrack(() => {
        if (scrollEl && followTail && atBottom && !userScrollHold && items.length > 0) {
          schedulePinToBottom();
        }
      });
    }
  });

  // Re-pin when the scroll viewport shrinks (e.g. DevRunCard, RequirementsCard, or SubThreadDock opens),
  // only while actively following the tail (!userScrollHold).
  $effect(() => {
    const el = scrollEl;
    if (!el) return;
    viewportHeight = el.clientHeight;
    syncScrollMetrics(el);
    const onPointerOrWheel = () => onUserScrollIntent();
    const onKey = (event: KeyboardEvent) => onUserScrollIntent(event);
    el.addEventListener("wheel", onPointerOrWheel, { passive: true });
    el.addEventListener("pointerdown", onPointerOrWheel, { passive: true });
    el.addEventListener("touchstart", onPointerOrWheel, { passive: true });
    el.addEventListener("keydown", onKey, { passive: true });
    const removeIntentListeners = () => {
      el.removeEventListener("wheel", onPointerOrWheel);
      el.removeEventListener("pointerdown", onPointerOrWheel);
      el.removeEventListener("touchstart", onPointerOrWheel);
      el.removeEventListener("keydown", onKey);
    };
    if (typeof ResizeObserver === "undefined") {
      return () => {
        removeIntentListeners();
        cancelPendingPin(true);
      };
    }
    let prevHeight = el.clientHeight;
    const ro = new ResizeObserver(() => {
      const nextHeight = el.clientHeight;
      const priorHeight = prevHeight > 0 ? prevHeight : lastClientHeight;
      const shrank = nextHeight < priorHeight;
      prevHeight = nextHeight;
      viewportHeight = nextHeight;
      if (
        followTail &&
        atBottom &&
        !userScrollHold &&
        items.length > 0 &&
        (shrank || el.scrollHeight - el.scrollTop - nextHeight > 1)
      ) {
        schedulePinToBottom();
      } else {
        syncScrollMetrics(el);
      }
    });
    ro.observe(el);
    return () => {
      removeIntentListeners();
      ro.disconnect();
      cancelPendingPin(true);
    };
  });

  function onUserScrollIntent(event?: KeyboardEvent): void {
    if (event && !SCROLL_KEYS.has(event.key)) return;
    cancelPendingPin(true);
  }

  function onScroll(): void {
    if (scrollEl) anchorScrollTop = scrollEl.scrollTop;
    const el = scrollEl;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (programmaticScroll) {
      syncScrollMetrics(el);
      return;
    }
    if (
      expectedProgrammaticScrollTop !== null &&
      Math.abs(el.scrollTop - expectedProgrammaticScrollTop) <= 2
    ) {
      expectedProgrammaticScrollTop = null;
      syncScrollMetrics(el);
      if (followTail && atBottom && !userScrollHold && distanceFromBottom > 1) {
        schedulePinToBottom();
      }
      return;
    }
    expectedProgrammaticScrollTop = null;
    if (
      followTail &&
      atBottom &&
      !userScrollHold &&
      scrollToTargetIndex === null &&
      el.scrollTop >= lastScrollTop - 1 &&
      (el.scrollHeight > lastScrollHeight || el.clientHeight < lastClientHeight)
    ) {
      // Content grew or viewport shrank while following the tail — stay pinned to bottom.
      schedulePinToBottom();
      syncScrollMetrics(el);
      return;
    }
    // Cancel any pending programmatic bottom pin so the view never snaps back.
    // Do not call virtualizer.cancelScroll() here so scrollToId reconciliation can finish;
    // genuine user interaction (wheel/pointer/touch/key) cancels in-flight commands immediately.
    cancelPendingPin(false);
    if (scrollToTargetIndex !== null) {
      userScrollHold = true;
      atBottom = distanceFromBottom < BOTTOM_SLOP_PX;
      syncScrollMetrics(el);
      return;
    }
    if (distanceFromBottom <= 1) {
      userScrollHold = false;
      atBottom = true;
    } else {
      userScrollHold = true;
      atBottom = distanceFromBottom < BOTTOM_SLOP_PX;
    }
    syncScrollMetrics(el);
  }

  function jumpToLatest(): void {
    atBottom = true;
    userScrollHold = false;
    pinToBottomNow();
    schedulePinToBottom();
  }

  function measure(node: HTMLDivElement, _index: number) {
    untrack(() => $virtualizer).measureElement(node);
    return {
      update() {
        untrack(() => $virtualizer).measureElement(node);
      },
      destroy() {
        const current = untrack(() => $virtualizer);
        current.measureElement(null);
        queueMicrotask(() => current.measureElement(null));
      },
    };
  }
</script>

<div class="relative flex min-h-0 flex-1 flex-col">
  <div
    bind:this={scrollEl}
    onscroll={onScroll}
    class="min-h-0 flex-1 overflow-y-auto overscroll-contain {klass}"
    role="log"
    aria-label={label}
    aria-live="off"
    style:overflow-anchor={header ? "none" : undefined}
    data-virtual-scroller
    data-bottom-padding={effectiveBottomPadding}
    data-testid={testId}
    tabindex="-1"
  >
    {#if header}
      <div class="flow-root" bind:offsetHeight={headerHeight}>{@render header()}</div>
    {/if}
    <div class="relative w-full" style:height="{totalSize}px">
      <div class="absolute top-0 left-0 w-full" style:transform="translateY({offset}px)">
        {#each visible as { index, item } (item.id)}
          <div data-index={index} data-row-id={item.id} use:measure={index}>
            {@render row(item)}
          </div>
        {/each}
      </div>
    </div>
  </div>
  {#if followTail && !atBottom && items.length > 0}
    <div
      class="flex shrink-0 justify-end border-t border-line px-6 py-1.5"
      data-testid="virtual-stream-jump-latest-bar"
    >
      <button
        type="button"
        class="pop-surface btn btn-sm shadow-sm"
        onclick={jumpToLatest}
        data-testid="virtual-stream-jump-latest"
      >
        <Icon name="chevronDown" size={13} />
        {i18n.t("stream.jumpToLatest")}
      </button>
    </div>
  {/if}
</div>
