<!--
  Direct-message intervention card: a direct user↔sub-thread exchange,
  mirrored into orc's context without starting an orc turn (unless @orc was
  mentioned) and shown collapsed to one line by default. This is not free: the
  sub-agent spends tokens acting on the steer, and the mirrored text makes
  orc's next turn larger. Show a token count only when tokens were actually
  reported, never a zero.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import type { InterventionItem } from "../../ipc/types";

  let { card }: { card: InterventionItem } = $props();
  let expanded = $state(false);
  const lead = $derived(card.silent ? i18n.t("steer.direct", { agent: card.agent }) : i18n.t("steer.told", { agent: card.agent }));
  const tokens = $derived(card.silent ? null : card.orcTokens > 0 ? card.orcTokens : null);
</script>

<div class="steer-stripes my-1.5 overflow-hidden rounded-control border-s-2 border-steer text-xs" data-testid="intervention-card" data-silent={card.silent || undefined}>
  <button
    type="button"
    class="flex w-full items-center gap-2 px-3 py-2 text-start"
    aria-expanded={expanded}
    onclick={() => (expanded = !expanded)}
  >
    <Icon name="corner" size={13} class="shrink-0 text-steer" />
    <span class="shrink-0 font-medium text-steer">{lead}{#if tokens !== null}{" · "}<span class="ms-0.5 inline-flex h-4 items-center rounded bg-steer px-1.5 text-2xs font-semibold text-on-steer tabular-nums" data-testid="orc-token-badge">{i18n.t("steer.tokens", { tokens })}</span>{/if}</span>
    {#if !expanded}<span class="min-w-0 truncate text-muted" dir="auto">“{card.userText}”</span>{/if}
    <Icon name={expanded ? "chevronDown" : "chevronRight"} size={13} class="ms-auto shrink-0 text-muted {expanded ? '' : 'rtl:-scale-x-100'}" />
  </button>
  {#if expanded}
    <div class="space-y-1 px-3 ps-8 pb-2">
      <p><span class="text-muted">{i18n.t("steer.you")}</span> <bdi>{card.userText}</bdi></p>
      <p><span class="text-muted">{i18n.t("steer.agent", { agent: card.agent })}</span> <bdi>{card.agentReply}</bdi></p>
    </div>
  {/if}
</div>
