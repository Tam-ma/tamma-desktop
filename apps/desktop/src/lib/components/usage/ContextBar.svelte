<!--
  Thread context window: used / limit with the provider's auto-compaction
  point drawn as a tick (only when reported).
-->
<script lang="ts">
  import { contextBar, type ContextWindow } from "../../usage/limits";
  import { fmtTokens } from "../../usage/model";

  let { context }: { context: ContextWindow } = $props();
  const bar = $derived(contextBar(context));
</script>

<div data-testid="context-window">
  <div class="flex items-baseline gap-2 text-[12px]">
    <span class="text-muted">Context window</span>
    <span class="ml-auto tabular-nums">{fmtTokens(context.usedTokens)} / {fmtTokens(context.limitTokens)}</span>
  </div>
  <div class="relative mt-1 h-1.5 rounded-full bg-meter" role="img" aria-label="Context window {Math.round(bar.pct)}% used{bar.tickPct !== null ? `, auto-compacts at ${Math.round(bar.tickPct)}%` : ''}">
    <span class="absolute inset-y-0 left-0 rounded-full {bar.tickPct !== null && bar.pct >= bar.tickPct ? 'bg-warn' : 'bg-accent'}" style:width="{bar.pct}%"></span>
    {#if bar.tickPct !== null}
      <span class="absolute -top-0.5 -bottom-0.5 w-0.5 rounded bg-fg/70" style:left="{bar.tickPct}%" data-testid="compaction-tick" title="Auto-compaction at {fmtTokens(context.compactAtTokens ?? 0)}"></span>
    {/if}
  </div>
  {#if context.compactAtTokens !== null}
    <p class="mt-1 text-[11px] text-faint">Auto-compacts at {fmtTokens(context.compactAtTokens)} tokens</p>
  {/if}
</div>
