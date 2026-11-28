<!--
  Mandatory virtualized stream (anti-leak rule #2). Only the visible window
  (+ overscan) is mounted — ~40–60 DOM rows regardless of history length —
  and rows are keyed by item id so streaming updates never remount siblings.
-->
<script lang="ts" generics="T extends { id: string }">
  import type { Snippet } from "svelte";
  import { untrack } from "svelte";
  import { createVirtualizer } from "@tanstack/svelte-virtual";

  interface Props {
    items: T[];
    row: Snippet<[T]>;
    label: string;
    estimateSize?: number;
    overscan?: number;
    /** Keep the view pinned to the newest row while the user is at the bottom. */
    followTail?: boolean;
    class?: string;
    testId?: string;
    /** Scroll this item id into view (e.g. ⌘K task jump), then call `onScrolled`. */
    scrollToId?: string | null;
    onScrolled?: () => void;
  }

  let {
    items,
    row,
    label,
    estimateSize = 56,
    overscan = 8,
    followTail = true,
    class: klass = "",
    testId = undefined,
    scrollToId = null,
    onScrolled = undefined,
  }: Props = $props();

  let scrollEl = $state<HTMLDivElement | null>(null);
  let atBottom = true;
  const BOTTOM_SLOP_PX = 48;

  const virtualizer = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    count: 0,
    getScrollElement: () => scrollEl,
    estimateSize: () => estimateSize,
    getItemKey: (index) => items[index]?.id ?? index,
  });

  $effect(() => {
    const count = items.length;
    const el = scrollEl;
    const os = overscan;
    // `setOptions` re-notifies the store; reading it untracked avoids a loop.
    const v = untrack(() => $virtualizer);
    v.setOptions({
      count,
      overscan: os,
      getScrollElement: () => el,
      estimateSize: () => estimateSize,
      getItemKey: (index) => items[index]?.id ?? index,
    });
    if (followTail && atBottom && count > 0) v.scrollToIndex(count - 1, { align: "end" });
  });

  $effect(() => {
    const target = scrollToId;
    if (!target) return;
    const index = items.findIndex((i) => i.id === target);
    if (index >= 0) {
      atBottom = false;
      untrack(() => $virtualizer).scrollToIndex(index, { align: "start" });
    }
    onScrolled?.();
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

  function onScroll(): void {
    const el = scrollEl;
    if (!el) return;
    atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < BOTTOM_SLOP_PX;
  }

  function measure(node: HTMLDivElement, _index: number) {
    untrack(() => $virtualizer).measureElement(node);
    return {
      update() {
        untrack(() => $virtualizer).measureElement(node);
      },
    };
  }
</script>

<div
  bind:this={scrollEl}
  onscroll={onScroll}
  class="min-h-0 overflow-y-auto overscroll-contain {klass}"
  role="log"
  aria-label={label}
  aria-live="off"
  data-virtual-scroller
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
