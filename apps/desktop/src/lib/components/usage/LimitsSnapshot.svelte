<!--
  Compact read-only Limits snapshot shared by the top-bar provider chip
  popover and the inline `/usage-limits` composer card. It renders the cached
  reading only; an automatic check (throttled to one per five minutes) is
  requested when it mounts.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatElapsed } from "../../usage/limits";
  import ContextBar from "./ContextBar.svelte";
  import PoolCard from "./PoolCard.svelte";

  let { showContext = false, onAccount = undefined }: { showContext?: boolean; onAccount?: ((id: string) => void) | undefined } = $props();
  const now = Date.now();
  $effect(() => {
    void usage.refresh();
  });
</script>

<div class="flex flex-col gap-2" data-testid="limits-snapshot">
  {#if usage.pools.length === 0}
    <p class="text-xs text-faint">No provider accounts reported yet.</p>
  {:else}
    {#each usage.pools as pool (pool.provider)}
      <PoolCard {pool} {now} compact {onAccount} />
    {/each}
  {/if}
  {#if showContext && daemon.state.context}
    <div class="rounded-xl border border-line bg-surface-2 p-2.5"><ContextBar context={daemon.state.context} /></div>
  {/if}
  <p class="text-2xs text-faint">
    {#if usage.loading}
      Checking limits…
    {:else if usage.checkedAt}
      {@const elapsed = formatElapsed(now - usage.checkedAt)}
      {elapsed ? i18n.t("usage.checkedAgo", { time: elapsed }) : i18n.t("usage.checkedJustNow")}
    {:else}
      Not checked yet
    {/if}
    {#if usage.error}<span class="text-warn"> · {usage.error}</span>{/if}
  </p>
</div>
