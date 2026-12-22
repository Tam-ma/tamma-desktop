<!--
  Pinned floating Usage & Limits mini-widget inside Tamma Desktop
  (Juice Quiet Studio "04 · Pinned Floating Mini-Widget").
  Shows a 66px pooled headroom ring gauge + Today & 7-day spend figures,
  with one-click refresh, expand-to-usage, and unpin.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import {
    buildFallbackWidgetSnapshot,
    formatResetCountdown,
    formatUsd,
    normalizeWidgetSnapshot,
    type WidgetSnapshotV1,
  } from "../../usage/widget-snapshot";
  import { isClaudeProvider } from "../../usage/claude-limits";
  import Icon from "../primitives/Icon.svelte";

  let { onClose }: { onClose: () => void } = $props();

  let snapshot = $state<WidgetSnapshotV1 | null>(null);
  let refreshing = $state(false);
  let nowMs = $state(Date.now());

  const activeSnap = $derived(snapshot ?? buildFallbackWidgetSnapshot(usage.accounts, nowMs));
  const pct = $derived(activeSnap.pooledRemainingPercent);
  const claudeModelLimits = $derived(
    activeSnap.accounts
      .filter((a) => isClaudeProvider(a.provider))
      .flatMap((a) => a.modelWeeklyLimits.map((m) => ({ key: `${a.id}:${m.model}`, ...m }))),
  );

  // 66px ring (r=26, circumference ≈ 163.36)
  const RADIUS = 26;
  const CIRC = 2 * Math.PI * RADIUS;
  const dashOffset = $derived(pct === null ? 0 : CIRC * (1 - pct / 100));
  const ringStroke = $derived.by(() => {
    if (pct === null) return "#88888e";
    if (pct === 0) return "#f07a7a";
    if (pct <= 25) return "#e8b65a";
    return "currentColor";
  });

  async function refresh(): Promise<void> {
    if (!daemon.connection.native && daemon.connection.phase !== "connected") return;
    refreshing = true;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "usage_widget", refresh: true } });
      const parsed = normalizeWidgetSnapshot(raw);
      if (parsed) snapshot = parsed;
    } catch {
      // Keep last reading cleanly.
    } finally {
      refreshing = false;
      nowMs = Date.now();
    }
  }

  $effect(() => {
    void refresh();
    const id = setInterval(() => void refresh(), 60_000);
    return () => clearInterval(id);
  });
</script>

<aside
  class="usage-mini-surface fixed end-4 bottom-10 z-40 w-[13.5rem] rounded-[14px] border border-line bg-surface p-3.5 text-xs text-fg shadow-xl"
  aria-label={i18n.t("usageWidget.pinned")}
  data-testid="usage-mini-widget"
>
  <div class="mb-2.5 flex items-center justify-between gap-2">
    <span class="flex items-center gap-1.5 text-[11.5px] font-medium text-fg">
      <Icon name="pin" size={11} class="text-[#8f7ff7]" />
      {i18n.t("usageWidget.pinned")}
    </span>
    <div class="flex items-center gap-1">
      {#if activeSnap.freshness === "offline"}
        <span class="rounded-full border border-[#f07a7a]/30 bg-[#f07a7a]/10 px-1.5 py-0.5 font-mono text-[8.5px] font-medium tracking-wider text-[#f07a7a] uppercase">
          {i18n.t("usageWidget.offline")}
        </span>
      {/if}
      <button
        type="button"
        class="inline-flex size-5 items-center justify-center rounded text-muted hover:bg-hover hover:text-fg"
        aria-label={i18n.t("usageWidget.refresh")}
        disabled={refreshing}
        onclick={() => void refresh()}
      >
        <Icon name="rotateCcw" size={11} class={refreshing ? "animate-spin" : ""} />
      </button>
      <button
        type="button"
        class="inline-flex size-5 items-center justify-center rounded text-muted hover:bg-hover hover:text-fg"
        aria-label={i18n.t("usageWidget.unpin")}
        onclick={onClose}
        data-testid="usage-mini-close"
      >
        <Icon name="x" size={11} />
      </button>
    </div>
  </div>

  <button
    type="button"
    class="flex w-full items-center gap-3.5 text-start"
    onclick={() => ui.openUsage("limits")}
    data-testid="usage-mini-open"
  >
    <div class="relative flex size-[62px] shrink-0 items-center justify-center">
      <svg class="size-full -rotate-90" viewBox="0 0 64 64" aria-hidden="true">
        <circle cx="32" cy="32" r={RADIUS} fill="none" stroke="currentColor" stroke-opacity="0.14" stroke-width="4.5" />
        <circle
          cx="32"
          cy="32"
          r={RADIUS}
          fill="none"
          stroke={ringStroke}
          stroke-width="4.5"
          stroke-linecap={pct === null ? "butt" : "round"}
          stroke-dasharray={pct === null ? "4 4" : `${CIRC}`}
          stroke-dashoffset={dashOffset}
          opacity={pct === null ? 0.7 : 1}
        />
      </svg>
      <span class="absolute font-mono text-[13px] font-medium tracking-tight tabular-nums">
        {pct !== null ? `${pct}%` : "—"}
      </span>
    </div>

    <div class="flex min-w-0 flex-1 flex-col gap-1.5">
      <div>
        <div class="text-[9px] font-medium tracking-wider text-faint uppercase">{i18n.t("usageWidget.today")}</div>
        <div class="font-mono text-[13px] font-medium tabular-nums text-fg">{formatUsd(activeSnap.spend.todayUsd)}</div>
      </div>
      <div>
        <div class="text-[9px] font-medium tracking-wider text-faint uppercase">{i18n.t("usageWidget.sevenDay")}</div>
        <div class="font-mono text-[13px] font-medium tabular-nums text-fg">{formatUsd(activeSnap.spend.weekUsd)}</div>
      </div>
    </div>
  </button>
  {#if claudeModelLimits.length > 0}
    <div class="mt-2 flex flex-col gap-0.5 border-t border-line pt-1.5">
      {#each claudeModelLimits as ml (ml.key)}
        {@const mReset = formatResetCountdown(ml.resetsAtMs, nowMs)}
        <div class="flex items-center justify-between gap-2 text-[10px] text-muted" data-testid="usage-mini-model-limit">
          <span class="truncate">{ml.label}</span>
          <span class="shrink-0 font-mono tabular-nums">
            {i18n.t("limits.used", { percent: Math.round(ml.usedPercent) })}{#if mReset} · {mReset}{/if}
          </span>
        </div>
      {/each}
    </div>
  {/if}
</aside>

<style>
  .usage-mini-surface {
    background-image:
      linear-gradient(to right, color-mix(in srgb, currentColor 3%, transparent) 1px, transparent 1px),
      linear-gradient(to bottom, color-mix(in srgb, currentColor 3%, transparent) 1px, transparent 1px);
    background-size: 14px 14px;
  }
</style>
