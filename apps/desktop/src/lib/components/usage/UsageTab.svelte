<!--
  Usage tab: token KPIs (input / output / cache read / cache write), cache hit
  rate and savings, estimated API-equivalent cost (kept apart from the
  subscription bill), tammad's three ledger buckets, sessions and turns, the
  trend chart and the Model Breakdown table (click a row for the drawer).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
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
    { key: "input", label: i18n.t("usage.tokens.input"), v: sum.tokens.input },
    { key: "output", label: i18n.t("usage.tokens.output"), v: sum.tokens.output },
    { key: "cacheRead", label: i18n.t("usage.tokens.cacheRead"), v: sum.tokens.cacheRead },
    { key: "cacheWrite", label: i18n.t("usage.tokens.cacheWrite"), v: sum.tokens.cacheWrite },
  ]);
</script>

<div class="flex flex-col gap-4" data-testid="usage-tab">
  {#if records.length === 0}
    <div class="rounded-xl border border-dashed border-line p-6 text-center text-[13px] text-muted" data-testid="usage-empty">
      {ui.usageEnv !== "all" ? i18n.t("usage.emptyOn", { environment: i18n.ltr(ui.usageEnv) }) : i18n.t("usage.empty")}
    </div>
  {/if}

  <div class="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
    <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.tokens")} data-testid="kpi-tokens">
      <p class="text-xs text-faint">{i18n.t("usage.tokens")}</p>
      <p class="text-xl font-semibold tabular-nums">{fmtTokens(sum.tokens.total)}</p>
      <dl class="mt-2 grid grid-cols-2 gap-x-3 gap-y-0.5 text-xs">
        {#each tokenSplit as t (t.key)}
          <dt class="text-faint">{t.label}</dt><dd class="text-end tabular-nums">{fmtTokens(t.v)}</dd>
        {/each}
      </dl>
    </section>
    <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.cache")} data-testid="kpi-cache">
      <p class="text-xs text-faint">{i18n.t("usage.cacheHitRate")}</p>
      <p class="text-xl font-semibold tabular-nums">{fmtPct(sum.cacheHitRate)}</p>
      <p class="mt-2 text-xs text-muted">{i18n.t("usage.cacheSaved", { amount: fmtUsd(sum.cacheSavingsUsd) })}</p>
      <p class="text-2xs text-faint">{i18n.t("usage.cacheFormula")}</p>
    </section>
    <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.cost")} data-testid="kpi-cost">
      <p class="text-xs text-faint">{i18n.t("usage.cost")}</p>
      <p class="text-xl font-semibold tabular-nums">{fmtUsd(sum.cost.total)}</p>
      <dl class="mt-2 grid grid-cols-2 gap-x-3 gap-y-0.5 text-xs">
        <dt class="text-faint">{i18n.t("usage.cost.standard")}</dt><dd class="text-end tabular-nums">{fmtUsd(sum.cost.standard)}</dd>
        <dt class="text-faint">{i18n.t("usage.cost.premium")}</dt><dd class="text-end tabular-nums" data-testid="cost-premium">{fmtUsd(sum.cost.premium)}</dd>
        <dt class="text-faint">{i18n.t("usage.cost.reported")}</dt><dd class="text-end tabular-nums">{fmtUsd(sum.cost.other)}</dd>
      </dl>
      <p class="mt-1 text-2xs text-faint">{i18n.t("usage.cost.note")}</p>
    </section>
    <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.activity")} data-testid="kpi-activity">
      <p class="text-xs text-faint">{i18n.t("usage.sessionsTurns")}</p>
      <p class="text-xl font-semibold tabular-nums">{i18n.number(sum.sessions)} · {i18n.number(sum.turns)}</p>
      <p class="mt-2 text-xs text-muted">{i18n.count("usage.providersActive", sum.providers.length)}</p>
      {#if sum.unpricedModels.length}<p class="text-2xs text-warn" data-testid="unpriced">{i18n.count("usage.unpricedModels", sum.unpricedModels.length)}</p>{/if}
    </section>
  </div>

  <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.record")} data-testid="ledger">
    <div class="mb-2 flex items-baseline gap-2">
      <h3 class="text-[13px] font-semibold">{i18n.t("usage.record")}</h3>
      <span class="text-2xs text-faint">{usage.ledger ? i18n.t("usage.record.noteVersion", { version: i18n.ltr(usage.ledger.priceBookVersion) }) : i18n.t("usage.record.note")}</span>
    </div>
    {#if usage.ledger}
      <div class="grid grid-cols-3 gap-2 text-xs">
        <div><p class="text-faint">{i18n.t("usage.record.actual")}</p><p class="font-semibold tabular-nums" data-testid="ledger-actual">{fmtUsd(usage.ledger.actualUsd)}</p><p class="text-2xs text-faint">{i18n.t("usage.record.actualNote")}</p></div>
        <div><p class="text-faint">{i18n.t("usage.record.estimated")}</p><p class="font-semibold tabular-nums" data-testid="ledger-estimated">{fmtUsd(usage.ledger.estimatedUsd)}</p><p class="text-2xs text-faint">{i18n.t("usage.record.estimatedNote")}</p></div>
        <div><p class="text-faint">{i18n.t("usage.record.imputed")}</p><p class="font-semibold tabular-nums" data-testid="ledger-imputed">{fmtUsd(usage.ledger.imputedUsd)}</p><p class="text-2xs text-faint">{i18n.t("usage.record.imputedNote")}</p></div>
      </div>
    {:else}
      <p class="text-xs text-faint">{usage.loading ? i18n.t("usage.record.loading") : i18n.t("usage.record.unavailable")}</p>
    {/if}
  </section>

  <section class="rounded-xl border border-line bg-surface-2 p-3" aria-label={i18n.t("usage.trend")}>
    <h3 class="mb-1 text-[13px] font-semibold">{ui.usageRange === "24h" ? i18n.t("usage.trend.hourly") : i18n.t("usage.trend.daily")}</h3>
    <TrendChart {points} />
  </section>

  <section class="rounded-xl border border-line bg-surface-2" aria-label={i18n.t("usage.models")} data-testid="model-breakdown">
    <h3 class="px-3 pt-3 text-[13px] font-semibold">{i18n.t("usage.models")}</h3>
    <div class="overflow-x-auto">
      <table class="mt-2 w-full min-w-[640px] text-xs">
        <thead class="text-start text-2xs text-faint">
          <tr class="border-b border-line">
            <th class="px-3 py-1.5 text-start font-normal">{i18n.t("common.model")}</th>
            <th class="px-2 py-1.5 text-end font-normal">{i18n.t("usage.tokens")}</th>
            <th class="px-2 py-1.5 text-end font-normal">{i18n.t("usage.cacheHit")}</th>
            <th class="px-2 py-1.5 text-end font-normal">{i18n.t("usage.perMillion")}</th>
            <th class="px-2 py-1.5 text-end font-normal">{i18n.t("usage.estCost")}</th>
            <th class="px-3 py-1.5 text-end font-normal">{i18n.t("usage.turns")}</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as r (r.model)}
            <tr class="cursor-pointer border-b border-line last:border-0 hover:bg-hover" data-testid="model-row" data-model={r.model}>
              <td class="px-3 py-1.5">
                <button type="button" class="text-start font-mono text-xs hover:text-accent-2" dir="ltr" aria-label={i18n.t("usage.model.open", { model: r.model })} onclick={() => (openModel = r.model)}>{r.model}</button>
                {#if r.source !== "automatic"}<span class="ms-1 chip !h-4 text-2xs {r.source === 'custom' ? 'text-accent-2' : 'text-warn'}">{i18n.t(`usage.source.${r.source}`)}</span>{/if}
                {#if r.mappedFrom.length}<span class="ms-1 text-2xs text-faint">{i18n.t("usage.model.mappedCount", { count: r.mappedFrom.length })}</span>{/if}
              </td>
              <td class="px-2 py-1.5 text-end tabular-nums">{fmtTokens(r.tokens)}</td>
              <td class="px-2 py-1.5 text-end tabular-nums">{fmtPct(r.cacheHitRate)}</td>
              <td class="px-2 py-1.5 text-end tabular-nums">{r.costPerM === null ? "—" : fmtUsd(r.costPerM)}</td>
              <td class="px-2 py-1.5 text-end tabular-nums">{fmtUsd(r.cost)}</td>
              <td class="px-3 py-1.5 text-end tabular-nums">{i18n.number(r.turns)}</td>
            </tr>
          {:else}
            <tr><td colspan="6" class="px-3 py-4 text-center text-faint">{i18n.t("usage.models.empty")}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>
</div>

<ModelDrawer row={openRow} records={records} range={ui.usageRange} {now} onClose={() => (openModel = null)} />
