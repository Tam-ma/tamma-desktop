<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const q = $derived(daemon.state.quota);
  const pct = $derived(q.sessionPct);
  const tone = $derived(
    q.level === "critical" ? "bg-danger" : q.level === "warn" ? "bg-warn" : q.level === "unknown" ? "bg-muted" : "bg-accent",
  );
</script>

<button
  type="button"
  class="flex items-center gap-2 rounded-md border border-border px-2 py-0.5 text-xs hover:bg-surface-2"
  onclick={() => (ui.utility = "usage")}
  aria-label="Provider quota: {q.provider} {q.account}, session {pct === null ? 'unknown' : `${pct}%`}"
>
  <span>{q.provider} {q.account}</span>
  <span class="relative h-1.5 w-14 overflow-hidden rounded-full bg-raised" aria-hidden="true">
    {#if pct === null}
      <span class="absolute inset-0 bg-[repeating-linear-gradient(45deg,transparent_0_3px,var(--color-border)_3px_6px)]"></span>
    {:else}
      <span class="absolute inset-y-0 left-0 {tone}" style:width="{pct}%"></span>
    {/if}
  </span>
</button>
