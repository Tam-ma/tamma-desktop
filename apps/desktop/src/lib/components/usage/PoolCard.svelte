<!--
  One provider's pooled subscription windows. Each window row shows the pooled
  percent left and a bar with one segment per account, kept in the same column
  across windows (accounts ordered soonest refill first). Hatched accent = what
  the next reset restores; hatched grey = unknown (never drawn as 0%); a dashed
  gap = the account does not report that window.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/i18n.svelte";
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
  /** A 0–100 reading as a whole percentage in the active locale. */
  const pct = (value: number) => i18n.percent(Math.round(value) / 100);
  const STATE_KEY: Record<string, MessageKey> = { active: "switcher.state.active", standby: "switcher.state.standby", exhausted: "switcher.state.exhausted", cooldown: "switcher.state.cooldown" };
  const statusLabel = (status: string) => (STATE_KEY[status] ? i18n.t(STATE_KEY[status]) : status);

  function segTitle(g: Segment): string {
    const name = accountLabel(g.accountId);
    if (g.gap) return i18n.t("limits.segment.gap", { name });
    if (g.leftPct === null) return i18n.t("limits.segment.unknown", { name });
    const left = i18n.t(g.coupled ? "limits.segment.leftCoupled" : "limits.segment.left", { name, percent: pct(g.leftPct) });
    if (g.restoreAt !== null && g.restorePct > 0) return i18n.t("limits.segment.refill", { left, percent: pct(g.restorePct), duration: formatCountdown(g.restoreAt - now) });
    return g.coupled ? i18n.t("limits.segment.noRefill", { left }) : left;
  }
</script>

<section class="rounded-xl border border-line bg-surface-2 {compact ? 'p-2.5' : 'p-3.5'}" data-testid="pool-card" data-provider={pool.provider} aria-label={i18n.t("limits.pool", { provider: providerLabel(pool.provider) })}>
  <header class="flex items-center gap-2">
    <h3 class="text-[13px] font-semibold">{providerLabel(pool.provider)}</h3>
    <span class="text-2xs text-faint">{i18n.count("limits.accounts", pool.accounts.length)}</span>
    {#if pool.stale}<span class="chip !h-5 border-warn/40 text-2xs text-warn">{i18n.t("limits.stale")}</span>{/if}
  </header>

  <div class="mt-2 flex flex-col {compact ? 'gap-2' : 'gap-3'}">
    {#each pool.windows as w (w.key)}
      <div data-testid="pool-window" data-window={w.key}>
        <div class="flex items-baseline gap-2 text-xs">
          <span class="text-muted">{w.label}</span>
          <span class="ms-auto font-semibold tabular-nums" data-testid="pool-left">{w.leftPct === null ? i18n.t("limits.unknown") : i18n.t("limits.left", { percent: pct(w.leftPct) })}</span>
        </div>
        <div class="mt-1 flex h-2 gap-0.5" role="img" aria-label={i18n.t("limits.window.summary", { window: w.label, left: w.leftPct === null ? i18n.t("common.unknown") : i18n.t("limits.left", { percent: pct(w.leftPct) }), count: w.segments.length })}>
          {#each w.segments as g (g.accountId)}
            <button
              type="button"
              class="relative h-full min-w-1 flex-1 overflow-hidden rounded-[3px] {g.gap ? 'border border-dashed border-border bg-transparent' : g.leftPct === null ? 'hatch bg-meter' : 'bg-meter'}"
              title={segTitle(g)}
              aria-label={segTitle(g)}
              data-testid="segment"
              data-state={g.gap ? "gap" : g.leftPct === null ? "unknown" : g.coupled ? "coupled" : "known"}
              onclick={() => onAccount?.(g.accountId)}
            >
              {#if g.leftPct !== null}
                <span class="absolute inset-y-0 start-0 {tone(g.leftPct)}" style:width="{g.leftPct}%"></span>
                {#if g.restorePct > 0}
                  <span class="hatch-accent absolute inset-y-0" style:inset-inline-start="{g.leftPct}%" style:width="{Math.min(g.restorePct, 100 - g.leftPct)}%" data-testid="restore-preview"></span>
                {/if}
              {/if}
            </button>
          {/each}
        </div>
        {#if !compact || w.nextResetAt !== null}
          <p class="mt-1 text-2xs text-faint" data-testid="next-reset">
            {#if w.nextResetAt !== null}
              {i18n.t("limits.nextReset", { duration: formatCountdown(w.nextResetAt - now), percent: pct(w.nextRestorePct) })}
            {:else if w.leftPct === null}
              {i18n.t("limits.noReading")}
            {:else}
              {i18n.t("limits.noEstimate")}
            {/if}
          </p>
        {/if}
      </div>
    {/each}
  </div>

  {#if !compact}
    <ol class="mt-3 flex flex-col gap-0.5 border-t border-line pt-2" aria-label={i18n.t("limits.accountsOrder")}>
      {#each pool.accounts as a, i (a.id)}
        <li>
          <button type="button" class="flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-start text-xs hover:bg-hover" onclick={() => onAccount?.(a.id)} data-testid="account-row">
            <span class="w-4 text-end font-mono text-2xs text-faint">{i18n.number(i + 1)}</span>
            <span class="min-w-0 flex-1 truncate">{a.label}</span>
            <span class="text-2xs text-faint">{a.plan}</span>
            {#if a.credits.length}<span class="chip !h-5 text-2xs" title={i18n.t("limits.credits")}>{i18n.count("limits.resets", a.credits.length)}</span>{/if}
            <span class="text-2xs {a.status === 'active' ? 'text-ok' : a.status === 'exhausted' ? 'text-danger' : 'text-faint'}">{statusLabel(a.status)}</span>
          </button>
        </li>
      {/each}
    </ol>
  {/if}
</section>
