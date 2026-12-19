<!--
  Original Subway-Line Queue Map for the Right-Pane Overview (D15-26).
  - Stations are tasks in order: done stations behind the current one are filled, the active
    station carries a "You are here" marker, and upcoming stations are labelled Planned.
  - Parallel work (sub-threads & fan-out children) branches off in distinct theme-token colours
    and rejoins cleanly at its fan-in station.
  - Blocked / waiting stations show a distinct diamond mark with the reason revealed on both
    hover and keyboard focus.
  - Auto-scrolls to keep "You are here" in view and flows right-to-left in Arabic (`dir="rtl"`).
-->
<script lang="ts">
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import {
    STATUS_META,
    type OverviewNodeTarget,
    type OverviewSubwayMap,
    type SubwayBranch,
    type SubwayStation,
  } from "../../overview/model";
  import { subwayScrollTarget } from "../../overview/subway-scroll";
  import Icon from "../primitives/Icon.svelte";

  let {
    map,
    onSelect,
  }: {
    map: OverviewSubwayMap;
    onSelect: (title: string, target: OverviewNodeTarget) => void;
  } = $props();

  const rtl = $derived(i18n.dir === "rtl");
  const STEP_X = 136;
  const PAD_X = 72;
  // Station labels sit above the line (under the "You are here" pill) so fan-out branches,
  // which run below the line, never cross them.
  const MAIN_Y = 74;
  const LABEL_TOP = MAIN_Y - 48;
  const BRANCH_FIRST_OFFSET = 40;
  const BRANCH_GAP_Y = 40;
  /** A branch off the last station (no later fan-in station yet) ends inside the line's padding. */
  const TAIL_X = PAD_X - 12;
  /** Half a branch pill's widest width (`max-w-[128px]`): its centre is kept this far from either edge. */
  const PILL_HALF = 64;

  const maxBranches = $derived(
    map.stations.reduce((max, st) => Math.max(max, st.branches.length), 0),
  );
  const svgWidth = $derived(Math.max(280, PAD_X * 2 + Math.max(0, map.stations.length - 1) * STEP_X));
  const svgHeight = $derived(
    maxBranches > 0 ? MAIN_Y + BRANCH_FIRST_OFFSET + maxBranches * BRANCH_GAP_Y + 18 : MAIN_Y + 16,
  );

  function branchY(branchOffsetIdx: number): number {
    return MAIN_Y + BRANCH_FIRST_OFFSET + branchOffsetIdx * BRANCH_GAP_Y;
  }

  function stationX(index: number): number {
    const count = map.stations.length;
    const visualIndex = rtl ? count - 1 - index : index;
    return PAD_X + visualIndex * STEP_X;
  }

  function branchPath(stationIdx: number, branch: SubwayBranch, branchOffsetIdx: number): string {
    const x1 = stationX(stationIdx);
    const rejoinIdx = Math.min(Math.max(branch.rejoinIndex, stationIdx), map.stations.length - 1);
    const x2 = rejoinIdx === stationIdx ? x1 + (rtl ? -TAIL_X : TAIL_X) : stationX(rejoinIdx);
    const by = branchY(branchOffsetIdx);
    const mid1 = x1 + (x2 - x1) * 0.25;
    const mid2 = x1 + (x2 - x1) * 0.75;
    return `M ${x1} ${MAIN_Y} C ${mid1} ${MAIN_Y}, ${mid1} ${by}, ${(x1 + x2) / 2} ${by} C ${mid2} ${by}, ${mid2} ${MAIN_Y}, ${x2} ${MAIN_Y}`;
  }

  function branchDotX(stationIdx: number, branch: SubwayBranch): number {
    const x1 = stationX(stationIdx);
    const rejoinIdx = Math.min(Math.max(branch.rejoinIndex, stationIdx), map.stations.length - 1);
    const x2 = rejoinIdx === stationIdx ? x1 + (rtl ? -TAIL_X : TAIL_X) : stationX(rejoinIdx);
    return (x1 + x2) / 2;
  }

  /** Where a branch pill is centred: over its branch, but never so near an edge that it clips. */
  function pillX(stationIdx: number, branch: SubwayBranch): number {
    return Math.min(Math.max(branchDotX(stationIdx, branch), PILL_HALF), svgWidth - PILL_HALF);
  }

  let hoveredId = $state<string | null>(null);
  let activeTip = $derived.by(() => {
    if (!hoveredId) return null;
    for (const st of map.stations) {
      if (st.id === hoveredId && st.reason) return { id: st.id, title: st.title, reason: st.reason, status: st.status };
      for (const br of st.branches) {
        if (br.id === hoveredId && br.reason) return { id: br.id, title: br.label, reason: br.reason, status: br.status };
      }
    }
    return null;
  });

  let scroller = $state<HTMLDivElement | null>(null);
  let userScrolled = false;
  let lastCenteredKey = "";

  const currentStationId = $derived(
    map.currentIndex >= 0 && map.currentIndex < map.stations.length
      ? map.stations[map.currentIndex]!.id
      : "",
  );
  const stationCount = $derived(map.stations.length);
  const currentIndex = $derived(map.currentIndex);

  /** Scroll only the subway map's own horizontal container so the outer right pane keeps its vertical scroll. */
  function centerCurrentHorizontally(): void {
    if (!scroller || scroller.clientWidth <= 0 || currentIndex < 0 || currentIndex >= stationCount) return;
    const current = map.stations[currentIndex];
    // Its branch pills come into view with it when they fit, so a pill is never half shown.
    const extents = (current?.branches ?? []).map((br) => {
      const x = pillX(currentIndex, br);
      return [x - PILL_HALF, x + PILL_HALF] as const;
    });
    scroller.scrollLeft = subwayScrollTarget({
      stationX: stationX(currentIndex),
      extents,
      clientWidth: scroller.clientWidth,
      maxScroll: Math.max(0, scroller.scrollWidth - scroller.clientWidth),
    });
  }

  // Re-center ONLY when the active station or reading direction changes — never on unrelated live updates.
  $effect(() => {
    const key = `${currentStationId}:${currentIndex}:${stationCount}:${rtl ? "rtl" : "ltr"}`;
    if (!scroller || !currentStationId) return;
    if (key === lastCenteredKey) return;
    lastCenteredKey = key;
    userScrolled = false;
    centerCurrentHorizontally();
    if (typeof requestAnimationFrame === "function") {
      const raf = requestAnimationFrame(() => {
        if (!userScrolled) centerCurrentHorizontally();
      });
      return () => cancelAnimationFrame(raf);
    }
  });

  // Stable ResizeObserver lifecycle bound only to the scroller element.
  $effect(() => {
    const el = scroller;
    if (!el || typeof ResizeObserver !== "function") return;
    const ro = new ResizeObserver(() => {
      if (!userScrolled) centerCurrentHorizontally();
    });
    ro.observe(el);
    return () => ro.disconnect();
  });
</script>

<!-- Esc dismisses the reason tooltip (WCAG 1.4.13). -->
<div
  class="flex flex-col gap-2"
  onkeydown={(e) => {
    if (e.key === "Escape" && hoveredId) {
      e.stopPropagation();
      hoveredId = null;
    }
  }}
  role="presentation"
  dir={i18n.dir}
  data-testid="subway-queue-map"
  data-direction={i18n.dir}
>
  {#if map.stations.length === 0}
    <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-4 text-center text-xs text-muted" data-testid="subway-queue-empty">
      <p class="font-medium text-fg">{i18n.t("overview.queue.emptyTitle")}</p>
      <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.queue.emptyBody")}</p>
    </div>
  {:else}
    <div class="flex items-center justify-between gap-2 text-2xs text-muted">
      <span dir="auto" class="truncate font-medium text-fg rtl:text-right" title={isolate(map.lineTitle)}>{map.lineTitle}</span>
      <span class="shrink-0 font-mono tabular-nums">
        {map.stations.filter((s) => s.status === "done").length}/{map.stations.length}
      </span>
    </div>

    <div
      bind:this={scroller}
      dir="ltr"
      class="relative overflow-x-auto rounded-lg border border-line bg-bg px-2 py-2"
      role="region"
      aria-label={i18n.t("overview.queue.mapAria")}
      onpointerdown={() => (userScrolled = true)}
      onwheel={() => (userScrolled = true)}
      ontouchstart={() => (userScrolled = true)}
    >
      <div class="relative" style:width="{svgWidth}px" style:height="{svgHeight}px">
        <svg
          width={svgWidth}
          height={svgHeight}
          viewBox="0 0 {svgWidth} {svgHeight}"
          class="pointer-events-none block"
          aria-hidden="true"
        >
          <!-- Main track segments (done segments solid ok; active/future segments muted) -->
          {#each map.stations as st, i (st.id)}
            {#if i < map.stations.length - 1}
              {@const x1 = stationX(i)}
              {@const x2 = stationX(i + 1)}
              {@const completedSeg = st.status === "done" && (i < map.currentIndex || map.stations[i + 1]?.status === "done")}
              <line
                x1={x1}
                y1={MAIN_Y}
                x2={x2}
                y2={MAIN_Y}
                stroke={completedSeg ? "var(--color-ok)" : "var(--color-border)"}
                stroke-width={completedSeg ? 4 : 3}
                stroke-dasharray={completedSeg ? undefined : "5 4"}
                stroke-linecap="round"
              />
            {/if}

            <!-- Parallel work branches fanning out and rejoining at fan-in station -->
            {#each st.branches as br, bIdx (br.id)}
              <path
                d={branchPath(i, br, bIdx)}
                fill="none"
                stroke={br.colorVar}
                stroke-width="2.5"
                stroke-linecap="round"
              />
            {/each}
          {/each}

          <!-- Main station glyphs -->
          {#each map.stations as st, i (st.id)}
            {@const cx = stationX(i)}
            {@const isAlert = st.status === "blocked" || st.status === "waiting_on_person"}
            {#if isAlert}
              <!-- Distinct diamond marker for blocked / waiting stations -->
              <polygon
                points="{cx},{MAIN_Y - 9} {cx + 9},{MAIN_Y} {cx},{MAIN_Y + 9} {cx - 9},{MAIN_Y}"
                fill={st.status === "blocked" ? "var(--color-danger)" : "var(--color-warn)"}
                stroke="var(--color-bg)"
                stroke-width="2"
              />
            {:else if st.isCurrent}
              <circle cx={cx} cy={MAIN_Y} r="11" fill="var(--color-accent)" fill-opacity="0.22" />
              <circle cx={cx} cy={MAIN_Y} r="7" fill="var(--color-accent)" stroke="var(--color-bg)" stroke-width="2" />
            {:else if st.status === "done"}
              <circle cx={cx} cy={MAIN_Y} r="7" fill="var(--color-ok)" stroke="var(--color-bg)" stroke-width="2" />
            {:else}
              <circle cx={cx} cy={MAIN_Y} r="6.5" fill="var(--color-bg)" stroke="var(--color-border-strong)" stroke-width="2.5" />
            {/if}

            <!-- Parallel branch station nodes -->
            {#each st.branches as br, bIdx (br.id)}
              {@const bx = pillX(i, br)}
              {@const by = branchY(bIdx)}
              {#if br.status === "blocked" || br.status === "waiting_on_person"}
                <polygon
                  points="{bx},{by - 7} {bx + 7},{by} {bx},{by + 7} {bx - 7},{by}"
                  fill={br.status === "blocked" ? "var(--color-danger)" : "var(--color-warn)"}
                  stroke="var(--color-bg)"
                  stroke-width="1.5"
                />
              {:else}
                <circle
                  cx={bx}
                  cy={by}
                  r="5.5"
                  fill={br.status === "done" ? "var(--color-ok)" : br.colorVar}
                  stroke="var(--color-bg)"
                  stroke-width="1.5"
                />
              {/if}
            {/each}
          {/each}
        </svg>

        <!-- Accessible interactive station buttons + labels overlaid on exact SVG coordinates -->
        {#each map.stations as st, i (st.id)}
          {@const cx = stationX(i)}
          {@const meta = STATUS_META[st.status]}
          {@const isAlert = st.status === "blocked" || st.status === "waiting_on_person"}
          {#if st.isCurrent}
            <div
              class="pointer-events-none absolute -translate-x-1/2 rounded-full bg-accent px-2 py-0.5 text-[10px] font-semibold whitespace-nowrap text-on-accent shadow"
              style:left="{cx}px"
              style:top="6px"
              data-testid="subway-you-are-here"
            >
              {i18n.t("overview.queue.youAreHere")}
            </div>
          {/if}

          <button
            type="button"
            dir={i18n.dir}
            class="absolute -translate-x-1/2 rounded px-1 py-0.5 text-center transition-colors hover:bg-surface-2 focus-visible:outline-2 focus-visible:outline-accent"
            style:left="{cx}px"
            style:top="{LABEL_TOP}px"
            style:width="120px"
            aria-label="{st.title} — {i18n.t(meta.labelKey)}{st.reason ? `: ${st.reason}` : ''}"
            aria-describedby={st.reason && hoveredId === st.id ? "subway-reason-tip" : undefined}
            aria-current={st.isCurrent ? "step" : undefined}
            data-testid="subway-station"
            data-station-id={st.id}
            data-status={st.status}
            data-current={st.isCurrent ? "true" : "false"}
            onmouseenter={() => (hoveredId = st.id)}
            onmouseleave={() => { if (hoveredId === st.id) hoveredId = null; }}
            onfocus={() => (hoveredId = st.id)}
            onblur={() => { if (hoveredId === st.id) hoveredId = null; }}
            onclick={() => onSelect(st.title, st.target)}
          >
            <span dir="auto" class="block truncate text-[11px] leading-4 font-medium text-fg" title={isolate(st.title)}>{st.title}</span>
            <span class="inline-flex max-w-full items-center justify-center gap-0.5 text-[10px] leading-4 {isAlert ? (st.status === 'blocked' ? 'text-danger' : 'text-warn') : st.isCurrent ? 'text-accent' : st.status === 'done' ? 'text-ok' : 'text-muted'}">
              <Icon name={meta.icon} size={10} />
              <span class="truncate">{i18n.t(meta.labelKey)}</span>
            </span>
            <!-- Covers the station glyph so clicking the dot opens the station too. -->
            <span class="block h-6"></span>
          </button>

          <!-- Parallel branch buttons -->
          {#each st.branches as br, bIdx (br.id)}
            {@const bx = pillX(i, br)}
            {@const by = branchY(bIdx)}
            {@const bMeta = STATUS_META[br.status]}
            <button
              type="button"
              dir={i18n.dir}
              class="absolute max-w-[128px] -translate-x-1/2 rounded border border-line bg-surface px-1.5 py-0.5 text-center text-[10px] leading-[14px] whitespace-normal text-fg shadow-sm hover:border-accent focus-visible:outline-2 focus-visible:outline-accent"
              style:left="{bx}px"
              data-half={PILL_HALF}
              style:top="{by + 9}px"
              aria-label="{br.role}: {br.label} — {i18n.t(bMeta.labelKey)}{br.reason ? `: ${br.reason}` : ''}"
              aria-describedby={br.reason && hoveredId === br.id ? "subway-reason-tip" : undefined}
              data-testid="subway-branch"
              data-branch-id={br.id}
              data-status={br.status}
              onmouseenter={() => (hoveredId = br.id)}
              onmouseleave={() => { if (hoveredId === br.id) hoveredId = null; }}
              onfocus={() => (hoveredId = br.id)}
              onblur={() => { if (hoveredId === br.id) hoveredId = null; }}
              onclick={() => onSelect(br.label, br.target)}
            >
              <span class="inline-flex flex-wrap items-center justify-center gap-x-1">
                <Icon name={bMeta.icon} size={10} class="shrink-0" />
                <span class="font-medium">{br.role}</span>
                <span dir="auto" class="break-words text-muted">{br.label}</span>
              </span>
            </button>
          {/each}
        {/each}
      </div>
    </div>

    {#if activeTip}
      <div
        id="subway-reason-tip"
        role="tooltip"
        class="flex items-start gap-2 rounded-md border px-2.5 py-1.5 text-xs {activeTip.status === 'blocked'
          ? 'border-danger/40 bg-danger/10 text-danger'
          : 'border-warn/40 bg-warn/10 text-warn'}"
        data-testid="subway-reason-tooltip"
      >
        <Icon name={activeTip.status === "blocked" ? "alert" : "clock"} size={13} class="mt-0.5 shrink-0" />
        <div class="min-w-0">
          <span class="font-semibold">{activeTip.title}:</span>
          <span class="ms-1">{activeTip.reason}</span>
        </div>
      </div>
    {/if}
  {/if}
</div>
