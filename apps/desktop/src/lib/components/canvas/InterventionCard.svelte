<!--
  Silent Direct-Steer Intervention Card: a direct user↔sub-thread exchange,
  absorbed into orc's context (0 orc tokens unless @orc was mentioned) and
  shown collapsed to one line by default.
-->
<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import type { InterventionItem } from "../../ipc/types";

  let { card }: { card: InterventionItem } = $props();
  let expanded = $state(false);
  const lead = $derived(card.silent ? "Silent · " : "@orc notified · ");
  const tokens = $derived(card.silent ? 0 : card.orcTokens);
</script>

<div class="steer-stripes my-1.5 ml-10 overflow-hidden rounded-r-lg border-l-2 border-steer text-xs" data-testid="intervention-card" data-silent={card.silent || undefined}>
  <button
    type="button"
    class="flex w-full items-center gap-2 px-3 py-1.5 text-left"
    aria-expanded={expanded}
    onclick={() => (expanded = !expanded)}
  >
    <Icon name="corner" size={13} class="shrink-0 text-steer" />
    <span class="shrink-0 font-medium text-steer">Direct → @{card.agent} · {lead}<span class="ml-0.5 inline-flex h-4 items-center rounded bg-steer px-1.5 text-[10px] font-semibold text-on-steer tabular-nums" data-testid="orc-token-badge">{tokens} orc tokens</span></span>
    {#if !expanded}<span class="min-w-0 truncate text-muted">“{card.userText}”</span>{/if}
    <Icon name={expanded ? "chevronDown" : "chevronRight"} size={13} class="ml-auto shrink-0 text-muted" />
  </button>
  {#if expanded}
    <div class="space-y-1 px-3 pb-2 pl-8">
      <p><span class="text-muted">you →</span> {card.userText}</p>
      <p><span class="text-muted">@{card.agent} →</span> {card.agentReply}</p>
    </div>
  {/if}
</div>
