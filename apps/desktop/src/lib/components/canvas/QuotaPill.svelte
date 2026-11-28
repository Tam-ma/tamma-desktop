<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  const q = $derived(daemon.state.quota);
  const pct = $derived(q.sessionPct);
  const tone = $derived(
    q.level === "critical" ? "bg-danger" : q.level === "warn" ? "bg-warn" : q.level === "unknown" ? "bg-muted" : "bg-accent",
  );
  const lastFailover = $derived(daemon.state.failover.at(-1) ?? null);
</script>

<button
  type="button"
  class="flex h-8 items-center gap-2 rounded-lg border px-2.5 text-xs transition-colors hover:bg-surface-2 {ui.view === 'providers' ? 'border-border-strong bg-raised' : 'border-border'}"
  onclick={() => ui.openView("providers")}
  aria-label="Provider quota: {q.provider} {q.account}, session {pct === null ? 'unknown' : `${pct}%`}"
  title="Providers & Quotas"
  data-testid="quota-pill"
>
  <Icon name="zap" size={14} class={q.level === "critical" ? "text-danger" : q.level === "warn" ? "text-warn" : "text-accent"} />
  <span class="hidden max-w-28 truncate font-medium @[46rem]:inline">{q.provider} {q.account}</span>
  <span class="relative h-1.5 w-14 overflow-hidden rounded-full bg-raised" aria-hidden="true">
    {#if pct === null}
      <span class="absolute inset-0 bg-[repeating-linear-gradient(45deg,transparent_0_3px,var(--color-border-strong)_3px_6px)]"></span>
    {:else}
      <span class="absolute inset-y-0 left-0 rounded-full {tone}" style:width="{pct}%"></span>
    {/if}
  </span>
  <span class="w-8 text-right font-mono text-[11px] text-muted tabular-nums">{pct === null ? "—" : `${pct}%`}</span>
  {#if lastFailover}
    <span class="flex items-center text-muted" title="Last failover: {lastFailover.from} → {lastFailover.to} ({lastFailover.reason})">
      <Icon name="swap" size={13} />
    </span>
  {/if}
</button>
