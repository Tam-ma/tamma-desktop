<!--
  Compact read-only Limits snapshot shared by the top-bar provider chip
  popover and the inline `/usage-limits` composer card. It renders the cached
  reading only; an automatic check (throttled to one per five minutes) is
  requested when it mounts.
-->
<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatCountdown } from "../../usage/limits";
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
    <p class="text-[12px] text-faint">No provider accounts reported yet.</p>
  {:else}
    {#each usage.pools as pool (pool.provider)}
      <PoolCard {pool} {now} compact {onAccount} />
    {/each}
  {/if}
  {#if showContext && daemon.state.context}
    <div class="rounded-xl border border-border bg-surface-2 p-2.5"><ContextBar context={daemon.state.context} /></div>
  {/if}
  <p class="text-[10.5px] text-faint">
    {usage.loading ? "Checking limits…" : usage.checkedAt ? `Checked ${formatCountdown(now - usage.checkedAt)} ago` : "From the event stream (no snapshot yet)"}
    {#if usage.error}<span class="text-warn"> · {usage.error}</span>{/if}
  </p>
</div>
