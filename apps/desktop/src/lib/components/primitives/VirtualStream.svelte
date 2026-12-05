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
  }

  let {
    items,
    row,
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
  }: Props = $props();

  let scrollEl = $state<HTMLDivElement | null>(null);
  let atBottom = $state(untrack(() => followTail));
  const BOTTOM_SLOP_PX = 48;
  const effectiveBottomPadding = $derived(followTail ? Math.max(0, Math.round(bottomPadding)) : 0);

  let programmaticScroll = false;
  let lastScrollTop = 0;
  let lastScrollHeight = 0;
  let lastClientHeight = 0;
  let pinRaf: number | null = null;
  let pinSeq = 0;
  let initialPinned = false;
  let prevItemCount = 0;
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

  function cancelPendingPin(): void {
    pinSeq += 1;
    if (pinRaf !== null) {
      cancelAnimationFrame(pinRaf);
      pinRaf = null;
    }
    untrack(() => $virtualizer).cancelScroll?.();
  }

  function pinToBottomNow(): void {
    const el = scrollEl;
    if (!el || !followTail || !atBottom || items.length === 0) return;
    programmaticScroll = true;
    const v = untrack(() => $virtualizer);
    // Never call scrollToIndex(last, { align: "end" }): virtual-core's async
    // reconcileScroll targets maxOffset - paddingEnd and can snap scrollTop
    // backward over the tail item/composer clearance. Cancel any in-flight
    // virtualizer scroll and advance directly to the true scroll end.
    v.cancelScroll?.();
    const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
    if (el.scrollTop < targetTop) {
      el.scrollTop = targetTop;
    }
    syncScrollMetrics(el);
    queueMicrotask(() => {
      programmaticScroll = false;
    });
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
    const padEnd = effectiveBottomPadding;
    // `setOptions` re-notifies the store; reading it untracked avoids a loop.
    const v = untrack(() => $virtualizer);
    v.setOptions({
      count,
      overscan: os,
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
        } else if (paddingGrew && followTail && atBottom && lastScrollHeight - lastScrollTop - lastClientHeight <= 1) {
          userScrollHold = false;
          schedulePinToBottom();
        }
      });
    }
  });

  $effect(() => {
    const target = scrollToId;
    if (!target) return;
    const index = items.findIndex((i) => i.id === target);
    if (index >= 0) {
      atBottom = false;
      userScrollHold = true;
      cancelPendingPin();
      untrack(() => $virtualizer).scrollToIndex(index, { align: "start" });
    }
    onScrolled?.();
  });

  let lastResetKey: number | undefined = untrack(() => resetScrollKey);
  $effect(() => {
    const key = resetScrollKey;
    if (key === undefined || key === lastResetKey) return;
    lastResetKey = key;
    untrack(() => {
      if (followTail && !scrollToId) {
        atBottom = true;
        userScrollHold = false;
        schedulePinToBottom();
      }
    });
  });

  const virtualRows = $derived($virtualizer.getVirtualItems());
  const totalSize = $derived($virtualizer.getTotalSize());
  const offset = $derived(virtualRows[0]?.start ?? 0);
  const visible = $derived(
    virtualRows.flatMap((r) => {
      const item = items[r.index];
      return item ? [{ index: r.index, item }] : [];
    }),
  );

  // Re-pin when streaming or async row measurements increase totalSize while following tail
  // (never after a manual user scroll until a new message arrives or the user jumps to latest).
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

  // Re-pin when the scroll viewport shrinks (e.g. DevRunCard, RequirementsCard, or SubThreadDock opens).
  $effect(() => {
    const el = scrollEl;
    if (!el) return;
    syncScrollMetrics(el);
    if (typeof ResizeObserver === "undefined") {
      return () => {
        cancelPendingPin();
      };
    }
    let prevHeight = el.clientHeight;
    const ro = new ResizeObserver(() => {
      const nextHeight = el.clientHeight;
      const shrank = nextHeight < prevHeight;
      prevHeight = nextHeight;
      if (followTail && atBottom && items.length > 0 && (shrank || (!userScrollHold && el.scrollHeight - el.scrollTop - nextHeight > 1))) {
        if (shrank) userScrollHold = false;
        schedulePinToBottom();
      } else {
        syncScrollMetrics(el);
      }
    });
    ro.observe(el);
    return () => {
      ro.disconnect();
      cancelPendingPin();
    };
  });

  function onScroll(): void {
    const el = scrollEl;
    if (!el) return;
    if (programmaticScroll) {
      syncScrollMetrics(el);
      return;
    }
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (
      followTail &&
      atBottom &&
      el.scrollTop >= lastScrollTop - 1 &&
      (el.scrollHeight > lastScrollHeight || el.clientHeight < lastClientHeight)
    ) {
      // Content grew or viewport shrank without the user scrolling up — stay pinned to bottom.
      userScrollHold = false;
      schedulePinToBottom();
      syncScrollMetrics(el);
      return;
    }
    // Genuine manual user scroll: cancel any pending programmatic pin so the view never snaps back.
    cancelPendingPin();
    userScrollHold = true;
    atBottom = distanceFromBottom < BOTTOM_SLOP_PX;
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
    data-virtual-scroller
    data-bottom-padding={effectiveBottomPadding}
    data-testid={testId}
    tabindex="-1"
  >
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
    <button
      type="button"
      class="pop-surface btn btn-sm absolute end-4 bottom-3 z-10 shadow-md"
      onclick={jumpToLatest}
      data-testid="virtual-stream-jump-latest"
    >
      <Icon name="chevronDown" size={13} />
      {i18n.t("stream.jumpToLatest")}
    </button>
  {/if}
</div>
