<!--
  Usage tab: token KPIs (input / output / cache read / cache write), cache hit
  rate and savings, estimated API-equivalent cost (kept apart from the
  subscription bill), tammad's three ledger buckets, sessions and turns, the
  trend chart and the Model Breakdown table (click a row for the drawer).
-->
<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { filterRecords, fmtPct, fmtTokens, fmtUsd, modelBreakdown, summarize, trend, type ModelRow } from "../../usage/model";
  import ModelDrawer from "./ModelDrawer.svelte";
  import TrendChart from "./TrendChart.svelte";

  let { now }: { now: number } = $props();

  const records = $derived(filterRecords(daemon.state.usage, { range: ui.usageRange, environment: ui.usageEnv, now }));
  const sum = $derived(summarize(records, usage.overrides));
  const points = $derived(trend(records, ui.usageRange, now, usage.overrides));
  const rows = $derived(modelBreakdown(records, usage.overrides));
  let openModel = $state<string | null>(null);
  const openRow = $derived<ModelRow | null>(openModel ? (rows.find((r) => r.model === openModel) ?? null) : null);
  const tokenSplit = $derived([
    { key: "input", label: "Input", v: sum.tokens.input },
    { key: "output", label: "Output", v: sum.tokens.output },
    { key: "cacheRead", label: "Cache read", v: sum.tokens.cacheRead },
    { key: "cacheWrite", label: "Cache write", v: sum.tokens.cacheWrite },
  ]);
</script>

<div class="flex flex-col gap-4" data-testid="usage-tab">
  {#if records.length === 0}
    <div class="rounded-xl border border-dashed border-border p-6 text-center text-[13px] text-muted" data-testid="usage-empty">
      No provider turns in this range{ui.usageEnv !== "all" ? ` on ${ui.usageEnv}` : ""}. Usage appears as PROVIDER_RUN.FINISH events arrive.
    </div>
  {/if}

  <div class="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
    <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="Tokens" data-testid="kpi-tokens">
      <p class="text-[11.5px] text-faint">Tokens</p>
      <p class="text-xl font-semibold tabular-nums">{fmtTokens(sum.tokens.total)}</p>
      <dl class="mt-2 grid grid-cols-2 gap-x-3 gap-y-0.5 text-[11.5px]">
        {#each tokenSplit as t (t.key)}
          <dt class="text-faint">{t.label}</dt><dd class="text-right tabular-nums">{fmtTokens(t.v)}</dd>
        {/each}
      </dl>
    </section>
    <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="Cache" data-testid="kpi-cache">
      <p class="text-[11.5px] text-faint">Cache hit rate</p>
      <p class="text-xl font-semibold tabular-nums">{fmtPct(sum.cacheHitRate)}</p>
      <p class="mt-2 text-[11.5px] text-muted">Saved <span class="font-semibold text-ok tabular-nums">{fmtUsd(sum.cacheSavingsUsd)}</span> vs. uncached input</p>
      <p class="text-[11px] text-faint">cache read ÷ (input + cache read)</p>
    </section>
    <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="Estimated API-equivalent cost" data-testid="kpi-cost">
      <p class="text-[11.5px] text-faint">Estimated API-equivalent cost</p>
      <p class="text-xl font-semibold tabular-nums">{fmtUsd(sum.cost.total)}</p>
      <dl class="mt-2 grid grid-cols-2 gap-x-3 gap-y-0.5 text-[11.5px]">
        <dt class="text-faint">Standard</dt><dd class="text-right tabular-nums">{fmtUsd(sum.cost.standard)}</dd>
        <dt class="text-faint">Fast / Premium</dt><dd class="text-right tabular-nums" data-testid="cost-premium">{fmtUsd(sum.cost.premium)}</dd>
        <dt class="text-faint">Provider-reported</dt><dd class="text-right tabular-nums">{fmtUsd(sum.cost.other)}</dd>
      </dl>
      <p class="mt-1 text-[10.5px] text-faint">What these tokens would cost at API rates — not your subscription bill.</p>
    </section>
    <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="Activity" data-testid="kpi-activity">
      <p class="text-[11.5px] text-faint">Sessions · turns</p>
      <p class="text-xl font-semibold tabular-nums">{sum.sessions.toLocaleString()} · {sum.turns.toLocaleString()}</p>
      <p class="mt-2 text-[11.5px] text-muted">{sum.providers.length} provider{sum.providers.length === 1 ? "" : "s"} active</p>
      {#if sum.unpricedModels.length}<p class="text-[11px] text-warn" data-testid="unpriced">{sum.unpricedModels.length} unpriced model{sum.unpricedModels.length === 1 ? "" : "s"} — set a custom price</p>{/if}
    </section>
  </div>

  <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="tammad ledger" data-testid="ledger">
    <div class="mb-2 flex items-baseline gap-2">
      <h3 class="text-[12.5px] font-semibold">tammad ledger</h3>
      <span class="text-[11px] text-faint">kept separate from the subscription bill{usage.ledger ? ` · price book ${usage.ledger.priceBookVersion}` : ""}</span>
    </div>
    {#if usage.ledger}
      <div class="grid grid-cols-3 gap-2 text-[12px]">
        <div><p class="text-faint">Actual</p><p class="font-semibold tabular-nums" data-testid="ledger-actual">{fmtUsd(usage.ledger.actualUsd)}</p><p class="text-[10.5px] text-faint">billed API spend</p></div>
        <div><p class="text-faint">Estimated</p><p class="font-semibold tabular-nums" data-testid="ledger-estimated">{fmtUsd(usage.ledger.estimatedUsd)}</p><p class="text-[10.5px] text-faint">priced from tokens</p></div>
        <div><p class="text-faint">Imputed</p><p class="font-semibold tabular-nums" data-testid="ledger-imputed">{fmtUsd(usage.ledger.imputedUsd)}</p><p class="text-[10.5px] text-faint">subscription value used</p></div>
      </div>
    {:else}
      <p class="text-[12px] text-faint">{usage.loading ? "Reading the ledger…" : "Ledger unavailable — Refresh to read provider.budget.status."}</p>
    {/if}
  </section>

  <section class="rounded-xl border border-border bg-surface-2 p-3" aria-label="Trend">
    <h3 class="mb-1 text-[12.5px] font-semibold">{ui.usageRange === "24h" ? "Hourly" : "Daily"} trend</h3>
    <TrendChart {points} />
  </section>

  <section class="rounded-xl border border-border bg-surface-2" aria-label="Model breakdown" data-testid="model-breakdown">
    <h3 class="px-3 pt-3 text-[12.5px] font-semibold">Model breakdown</h3>
    <div class="overflow-x-auto">
      <table class="mt-2 w-full min-w-[640px] text-[12px]">
        <thead class="text-left text-[11px] text-faint">
          <tr class="border-b border-border">
            <th class="px-3 py-1.5 font-normal">Model</th>
            <th class="px-2 py-1.5 text-right font-normal">Tokens</th>
            <th class="px-2 py-1.5 text-right font-normal">Cache hit</th>
            <th class="px-2 py-1.5 text-right font-normal">Per 1M</th>
            <th class="px-2 py-1.5 text-right font-normal">Est. cost</th>
            <th class="px-3 py-1.5 text-right font-normal">Turns</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as r (r.model)}
            <tr class="cursor-pointer border-b border-border last:border-0 hover:bg-hover" data-testid="model-row" data-model={r.model}>
              <td class="px-3 py-1.5">
                <button type="button" class="text-left font-mono text-[12px] hover:text-accent-2" aria-label="Open {r.model} details" onclick={() => (openModel = r.model)}>{r.model}</button>
                {#if r.source !== "automatic"}<span class="ml-1 chip !h-4 text-[9.5px] {r.source === 'custom' ? 'text-accent-2' : 'text-warn'}">{r.source}</span>{/if}
                {#if r.mappedFrom.length}<span class="ml-1 text-[10.5px] text-faint">+{r.mappedFrom.length} mapped</span>{/if}
              </td>
              <td class="px-2 py-1.5 text-right tabular-nums">{fmtTokens(r.tokens)}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{fmtPct(r.cacheHitRate)}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{r.costPerM === null ? "—" : fmtUsd(r.costPerM)}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{fmtUsd(r.cost)}</td>
              <td class="px-3 py-1.5 text-right tabular-nums">{r.turns.toLocaleString()}</td>
            </tr>
          {:else}
            <tr><td colspan="6" class="px-3 py-4 text-center text-faint">No models in range.</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>
</div>

<ModelDrawer row={openRow} records={records} range={ui.usageRange} {now} onClose={() => (openModel = null)} />
