<!--
  Thread context window: used / limit with the provider's auto-compaction
  point drawn as a tick (only when reported).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { contextBar, type ContextWindow } from "../../usage/limits";
  import { fmtTokens } from "../../usage/model";

  let { context }: { context: ContextWindow } = $props();
  const bar = $derived(contextBar(context));
</script>

<div data-testid="context-window">
  <div class="flex items-baseline gap-2 text-xs">
    <span class="text-muted">{i18n.t("limits.context")}</span>
    <span class="ms-auto tabular-nums">{fmtTokens(context.usedTokens)} / {fmtTokens(context.limitTokens)}</span>
  </div>
  <div class="relative mt-1 h-1.5 rounded-full bg-meter" role="img" aria-label={bar.tickPct !== null ? i18n.t("limits.context.usedCompacts", { percent: i18n.percent(Math.round(bar.pct) / 100), at: i18n.percent(Math.round(bar.tickPct) / 100) }) : i18n.t("limits.context.used", { percent: i18n.percent(Math.round(bar.pct) / 100) })}>
    <span class="absolute inset-y-0 start-0 rounded-full {bar.tickPct !== null && bar.pct >= bar.tickPct ? 'bg-warn' : 'bg-accent'}" style:width="{bar.pct}%"></span>
    {#if bar.tickPct !== null}
      <span class="absolute -top-0.5 -bottom-0.5 w-0.5 rounded bg-fg/70" style:inset-inline-start="{bar.tickPct}%" data-testid="compaction-tick" title={i18n.t("limits.context.compactsAt", { tokens: fmtTokens(context.compactAtTokens ?? 0) })}></span>
    {/if}
  </div>
  {#if context.compactAtTokens !== null}
    <p class="mt-1 text-2xs text-faint">{i18n.t("limits.context.compactsAt", { tokens: fmtTokens(context.compactAtTokens) })}</p>
  {/if}
</div>
