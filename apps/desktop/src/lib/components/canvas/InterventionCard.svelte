<!--
  Silent Direct-Steer Intervention Card: a direct user↔sub-thread exchange,
  absorbed into orc's context (0 orc tokens unless @orc was mentioned) and
  shown collapsed to one line by default.
-->
<script lang="ts">
  import type { InterventionItem } from "../../ipc/types";

  let { card }: { card: InterventionItem } = $props();
  let expanded = $state(false);
  const meta = $derived(card.silent ? "Silent · 0 orc tokens" : `@orc notified · ${card.orcTokens} orc tokens`);
</script>

<div class="my-1 ml-10 rounded-r-md border-l-2 border-steer bg-steer/5 text-xs" data-testid="intervention-card">
  <button
    type="button"
    class="flex w-full items-center gap-2 px-3 py-1.5 text-left"
    aria-expanded={expanded}
    onclick={() => (expanded = !expanded)}
  >
    <span class="font-medium text-steer">↳ Direct → @{card.agent} · {meta}</span>
    {#if !expanded}<span class="truncate text-muted">“{card.userText}”</span>{/if}
    <span class="ml-auto text-muted" aria-hidden="true">{expanded ? "▾" : "▸"}</span>
  </button>
  {#if expanded}
    <div class="space-y-1 px-3 pb-2">
      <p><span class="text-muted">you →</span> {card.userText}</p>
      <p><span class="text-muted">@{card.agent} →</span> {card.agentReply}</p>
    </div>
  {/if}
</div>
