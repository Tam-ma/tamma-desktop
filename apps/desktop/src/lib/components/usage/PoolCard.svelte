<!--
  One provider's pooled subscription windows. Each window row shows the pooled
  percent left and a bar with one segment per account, kept in the same column
  across windows (accounts ordered soonest refill first). Hatched accent = what
  the next reset restores; hatched grey = unknown (never drawn as 0%); a dashed
  gap = the account does not report that window.
-->
<script lang="ts">
  import { formatCountdown, type ProviderPool, type Segment } from "../../usage/limits";
  import { providerLabel } from "../../usage/model";

  let {
    pool,
    now,
    compact = false,
    onAccount = undefined,
  }: { pool: ProviderPool; now: number; compact?: boolean; onAccount?: ((accountId: string) => void) | undefined } = $props();

  const tone = (left: number) => (left <= 10 ? "bg-danger" : left <= 30 ? "bg-warn" : "bg-ok");
  const accountLabel = (id: string) => pool.accounts.find((a) => a.id === id)?.label ?? id;

  function segTitle(g: Segment): string {
    const name = accountLabel(g.accountId);
    if (g.gap) return `${name}: does not report this window`;
    if (g.leftPct === null) return `${name}: unknown — refresh Limits for a new reading`;
    const refill = g.restoreAt !== null && g.restorePct > 0 ? ` · +${Math.round(g.restorePct)}% in ${formatCountdown(g.restoreAt - now)}` : g.coupled ? " · no refill estimate" : "";
    return `${name}: ${Math.round(g.leftPct)}% left${g.coupled ? " (weekly quota exhausted)" : ""}${refill}`;
  }
</script>

<section class="rounded-xl border border-border bg-surface-2 {compact ? 'p-2.5' : 'p-3.5'}" data-testid="pool-card" data-provider={pool.provider} aria-label="{providerLabel(pool.provider)} limits">
  <header class="flex items-center gap-2">
    <h3 class="text-[13px] font-semibold">{providerLabel(pool.provider)}</h3>
    <span class="text-[11px] text-faint">{pool.accounts.length} account{pool.accounts.length === 1 ? "" : "s"}</span>
    {#if pool.stale}<span class="chip !h-5 border-warn/40 text-[10px] text-warn">stale</span>{/if}
  </header>

  <div class="mt-2 flex flex-col {compact ? 'gap-2' : 'gap-3'}">
    {#each pool.windows as w (w.key)}
      <div data-testid="pool-window" data-window={w.key}>
        <div class="flex items-baseline gap-2 text-[12px]">
          <span class="text-muted">{w.label}</span>
          <span class="ml-auto font-semibold tabular-nums" data-testid="pool-left">{w.leftPct === null ? "Unknown" : `${Math.round(w.leftPct)}% left`}</span>
        </div>
        <div class="mt-1 flex h-2 gap-0.5" role="img" aria-label="{w.label}: {w.leftPct === null ? 'unknown' : `${Math.round(w.leftPct)}% left`} across {w.segments.length} accounts">
          {#each w.segments as g (g.accountId)}
            <button
              type="button"
              class="relative h-full min-w-1 flex-1 overflow-hidden rounded-[3px] {g.gap ? 'border border-dashed border-border-strong bg-transparent' : g.leftPct === null ? 'hatch bg-meter' : 'bg-meter'}"
              title={segTitle(g)}
              aria-label={segTitle(g)}
              data-testid="segment"
              data-state={g.gap ? "gap" : g.leftPct === null ? "unknown" : g.coupled ? "coupled" : "known"}
              onclick={() => onAccount?.(g.accountId)}
            >
              {#if g.leftPct !== null}
                <span class="absolute inset-y-0 left-0 {tone(g.leftPct)}" style:width="{g.leftPct}%"></span>
                {#if g.restorePct > 0}
                  <span class="hatch-accent absolute inset-y-0" style:left="{g.leftPct}%" style:width="{Math.min(g.restorePct, 100 - g.leftPct)}%" data-testid="restore-preview"></span>
                {/if}
              {/if}
            </button>
          {/each}
        </div>
        {#if !compact || w.nextResetAt !== null}
          <p class="mt-1 text-[11px] text-faint" data-testid="next-reset">
            {#if w.nextResetAt !== null}
              Next reset in {formatCountdown(w.nextResetAt - now)} · hands back {Math.round(w.nextRestorePct)}% of total capacity
            {:else if w.leftPct === null}
              No reading yet
            {:else}
              No refill estimate — reset times not reported
            {/if}
          </p>
        {/if}
      </div>
    {/each}
  </div>

  {#if !compact}
    <ol class="mt-3 flex flex-col gap-0.5 border-t border-border pt-2" aria-label="Accounts, soonest refill first">
      {#each pool.accounts as a, i (a.id)}
        <li>
          <button type="button" class="flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-[12px] hover:bg-hover" onclick={() => onAccount?.(a.id)} data-testid="account-row">
            <span class="w-4 text-right font-mono text-[10.5px] text-faint">{i + 1}</span>
            <span class="min-w-0 flex-1 truncate">{a.label}</span>
            <span class="text-[11px] text-faint">{a.plan}</span>
            {#if a.credits.length}<span class="chip !h-5 text-[10px]" title="Banked reset credits">{a.credits.length} reset{a.credits.length === 1 ? "" : "s"}</span>{/if}
            <span class="text-[11px] {a.status === 'active' ? 'text-ok' : a.status === 'exhausted' ? 'text-danger' : 'text-faint'}">{a.status}</span>
          </button>
        </li>
      {/each}
    </ol>
  {/if}
</section>
