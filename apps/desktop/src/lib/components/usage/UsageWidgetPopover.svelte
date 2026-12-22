<!--
  In-app Usage & Limits compact StatusBar popover (Juice Quiet Studio "04 · Menu Bar Popover").
  Reads `provider.usage.widget` (with live fallback to `usage.accounts`) and lets the user
  pin/unpin the floating mini-widget or jump straight to Usage & Limits.
-->
<script lang="ts">
  import { Popover } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import {
    buildFallbackWidgetSnapshot,
    formatCompactTokens,
    formatResetCountdown,
    formatUsd,
    normalizeWidgetSnapshot,
    type WidgetAccountState,
    type WidgetSnapshotV1,
  } from "../../usage/widget-snapshot";
  import { isClaudeProvider } from "../../usage/claude-limits";
  import Icon from "../primitives/Icon.svelte";

  let {
    pinned = $bindable(false),
    onPinChange = undefined,
  }: {
    pinned?: boolean;
    onPinChange?: ((next: boolean) => void) | undefined;
  } = $props();

  let open = $state(false);
  let refreshing = $state(false);
  let snapshot = $state<WidgetSnapshotV1 | null>(null);
  let panel = $state<HTMLElement | null>(null);
  let nowMs = $state(Date.now());

  const activeSnap = $derived(snapshot ?? buildFallbackWidgetSnapshot(usage.accounts, nowMs));
  // Show the top 4 accounts plus any Claude accounts that report per-model weekly limits so
  // Settings/widget always displays every Claude model with its own weekly limit.
  const topAccounts = $derived.by(() => {
    const first = activeSnap.accounts.slice(0, 4);
    const seen = new Set(first.map((a) => a.id));
    const extraClaude = activeSnap.accounts.filter(
      (a) => !seen.has(a.id) && isClaudeProvider(a.provider) && a.modelWeeklyLimits.length > 0,
    );
    return [...first, ...extraClaude];
  });

  const staleMinutes = $derived(Math.max(1, Math.round((nowMs - activeSnap.generatedAtMs) / 60_000)));

  const pillTone = $derived.by(() => {
    const pct = activeSnap.pooledRemainingPercent;
    if (activeSnap.freshness === "offline") return "text-danger";
    if (pct === null) return "text-muted";
    if (pct === 0) return "text-danger";
    if (pct <= 25) return "text-warn";
    return "text-ok";
  });

  function dotColor(state: WidgetAccountState): string {
    switch (state) {
      case "active": return "bg-[#5ccb8a]";
      case "low": return "bg-[#e8b65a]";
      case "exhausted": return "bg-[#f07a7a]";
      case "unknown": return "bg-[#88888e]";
    }
  }

  function barColor(state: WidgetAccountState): string {
    switch (state) {
      case "active": return "bg-fg";
      case "low": return "bg-[#e8b65a]";
      case "exhausted": return "bg-[#f07a7a]";
      case "unknown": return "bg-[#88888e]/50";
    }
  }

  async function loadWidget(refresh: boolean): Promise<void> {
    if (!daemon.connection.native && daemon.connection.phase !== "connected") return;
    refreshing = true;
    nowMs = Date.now();
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "usage_widget", refresh } });
      const parsed = normalizeWidgetSnapshot(raw);
      if (parsed) snapshot = parsed;
    } catch {
      // Keep fallback or cached snapshot cleanly; never destroy visible state.
    } finally {
      refreshing = false;
      nowMs = Date.now();
    }
  }

  function handleOpenChange(next: boolean): void {
    if (next) void loadWidget(false);
  }

  function togglePin(): void {
    pinned = !pinned;
    onPinChange?.(pinned);
  }

  function openUsageView(): void {
    open = false;
    ui.openUsage("limits");
  }
</script>

<Popover.Root bind:open onOpenChange={handleOpenChange}>
  <Popover.Trigger
    class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg data-[state=open]:bg-active {pillTone}"
    aria-label={i18n.t("usageWidget.title")}
    title={i18n.t("usageWidget.title")}
    data-testid="usage-widget-trigger"
  >
    <Icon name="gauge" size={13} />
    <span class="font-mono text-2xs font-medium tabular-nums" data-testid="usage-widget-pill-pct">
      {activeSnap.pooledRemainingPercent !== null ? `${activeSnap.pooledRemainingPercent}%` : "—"}
    </span>
  </Popover.Trigger>

  <Popover.Portal>
    <Popover.Content
      bind:ref={panel}
      side="top"
      sideOffset={8}
      align="start"
      class="usage-widget-surface z-50 w-[21.5rem] max-w-[calc(100vw-1rem)] rounded-[14px] border border-line bg-surface p-4 text-xs text-fg shadow-lg outline-none"
      tabindex={-1}
      aria-label={i18n.t("usageWidget.title")}
      onOpenAutoFocus={(e) => {
        e.preventDefault();
        panel?.focus();
      }}
      data-testid="usage-widget-popover"
    >
      <div class="mb-3 flex items-center justify-between gap-2">
        <span class="text-[13px] font-medium tracking-[-0.01em] text-fg">{i18n.t("usageWidget.title")}</span>
        <div class="flex items-center gap-1.5">
          {#if activeSnap.freshness === "offline"}
            <span class="inline-flex items-center gap-1 rounded-full border border-[#f07a7a]/30 bg-[#f07a7a]/10 px-2 py-0.5 font-mono text-[9.5px] font-medium tracking-wider text-[#f07a7a] uppercase" data-testid="usage-widget-freshness">
              <span class="size-1.5 rounded-full bg-[#f07a7a]" aria-hidden="true"></span>
              {i18n.t("usageWidget.offline")}
            </span>
          {:else if activeSnap.freshness === "stale"}
            <span class="inline-flex items-center gap-1 rounded-full border border-[#e8b65a]/30 bg-[#e8b65a]/10 px-2 py-0.5 font-mono text-[9.5px] font-medium tracking-wider text-[#e8b65a] uppercase" data-testid="usage-widget-freshness">
              <span class="size-1.5 rounded-full bg-[#e8b65a]" aria-hidden="true"></span>
              {i18n.t("usageWidget.stale", { mins: staleMinutes })}
            </span>
          {/if}
          <button
            type="button"
            class="inline-flex size-6 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-fg {pinned ? 'text-[#8f7ff7]' : ''}"
            aria-label={pinned ? i18n.t("usageWidget.unpin") : i18n.t("usageWidget.pin")}
            title={pinned ? i18n.t("usageWidget.unpin") : i18n.t("usageWidget.pin")}
            onclick={togglePin}
            data-testid="usage-widget-pin"
          >
            <Icon name="pin" size={12} />
          </button>
          <button
            type="button"
            class="inline-flex size-6 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-fg"
            aria-label={i18n.t("usageWidget.refresh")}
            title={i18n.t("usageWidget.refresh")}
            disabled={refreshing}
            onclick={() => void loadWidget(true)}
            data-testid="usage-widget-refresh"
          >
            <Icon name="rotateCcw" size={12} class={refreshing ? "animate-spin" : ""} />
          </button>
        </div>
      </div>

      {#if topAccounts.length === 0}
        <p class="py-3 text-muted" data-testid="usage-widget-empty">{i18n.t("usageWidget.empty")}</p>
      {:else}
        <ul class="divide-y divide-line" data-testid="usage-widget-accounts">
          {#each topAccounts as acc (acc.id)}
            {@const reset = formatResetCountdown(acc.resetsAtMs, nowMs)}
            <li class="flex flex-col gap-1.5 py-2 first:pt-0.5" data-testid="usage-widget-row" data-state={acc.state}>
              <div class="flex items-center justify-between gap-2 text-[11.5px]">
                <span class="flex min-w-0 items-center gap-1.5 font-medium text-fg">
                  <span class="size-1.5 shrink-0 rounded-full {dotColor(acc.state)}" aria-hidden="true"></span>
                  <span class="truncate" dir="auto">{acc.label}</span>
                </span>
                <span class="flex shrink-0 items-center gap-2 font-mono text-[10.5px] tabular-nums text-muted">
                  {#if acc.state === "exhausted"}
                    <span class="text-[#f07a7a]">{i18n.t("usageWidget.exhausted")}</span>
                  {:else if acc.state === "unknown"}
                    <span>{i18n.t("usageWidget.unknown")}</span>
                  {:else if reset}
                    <span>{reset}</span>
                  {/if}
                  <span class="font-medium text-fg">
                    {acc.remainingPercent !== null ? `${acc.remainingPercent}%` : "—"}
                  </span>
                </span>
              </div>
              <div class="h-1 w-full overflow-hidden rounded-full bg-surface-2">
                {#if acc.state === "unknown"}
                  <div class="usage-widget-hatched h-full w-full rounded-full"></div>
                {:else}
                  <div
                    class="h-full rounded-full transition-all duration-300 {barColor(acc.state)}"
                    style="width: {acc.remainingPercent ?? 0}%"
                  ></div>
                {/if}
              </div>
              {#if acc.modelWeeklyLimits.length > 0}
                <div class="flex flex-col gap-0.5 ps-3 pt-0.5">
                  {#each acc.modelWeeklyLimits as ml (ml.model)}
                    {@const mReset = formatResetCountdown(ml.resetsAtMs, nowMs)}
                    <div class="flex items-center justify-between gap-2 text-[10px] text-muted" data-testid="usage-widget-model-limit">
                      <span class="truncate">{ml.label}</span>
                      <span class="shrink-0 font-mono tabular-nums">
                        {i18n.t("limits.used", { percent: Math.round(ml.usedPercent) })}{#if mReset} · {mReset}{/if}
                      </span>
                    </div>
                  {/each}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}

      <div class="mt-3 flex items-center justify-between gap-2 border-t border-line pt-2.5">
        <div class="flex flex-col gap-0.5">
          <div class="flex items-baseline gap-1.5 font-mono text-[11.5px] tabular-nums" data-testid="usage-widget-spend">
            <span class="font-medium text-fg">{formatUsd(activeSnap.spend.todayUsd)}</span>
            <span class="text-faint">/</span>
            <span class="text-muted">{formatUsd(activeSnap.spend.weekUsd)}</span>
            {#if activeSnap.spend.weekTokens > 0}
              <span class="text-[10px] text-faint">· {formatCompactTokens(activeSnap.spend.weekTokens)}</span>
            {/if}
          </div>
          <span class="text-[9.5px] text-faint">{i18n.t("usageWidget.costNote")}</span>
        </div>
        <button
          type="button"
          class="shrink-0 text-[11px] font-medium text-muted transition-colors hover:text-fg"
          onclick={openUsageView}
          data-testid="usage-widget-open"
        >
          {i18n.t("usageWidget.openUsage")} ↗
        </button>
      </div>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>

<style>
  .usage-widget-surface {
    background-image:
      linear-gradient(to right, color-mix(in srgb, currentColor 3%, transparent) 1px, transparent 1px),
      linear-gradient(to bottom, color-mix(in srgb, currentColor 3%, transparent) 1px, transparent 1px);
    background-size: 14px 14px;
  }

  .usage-widget-hatched {
    background: repeating-linear-gradient(
      -45deg,
      rgba(136, 136, 142, 0.28),
      rgba(136, 136, 142, 0.28) 3px,
      transparent 3px,
      transparent 6px
    );
  }
</style>
