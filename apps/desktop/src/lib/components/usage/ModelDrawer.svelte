<!--
  Model drill-down from the Breakdown table: trend, cache hit rate, cost per
  1M tokens, **Set custom price** (input / output / cache read / cache write
  USD per 1M; blank cache rates use the input rate, 0 = free) and **Map to**
  (fold this model's tokens and cost into another model id).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { Dialog } from "bits-ui";
  import { usage } from "../../stores/usage.svelte";
  import { fmtPct, fmtTokens, fmtUsd, recordsForModel, resolvePrice, trend, type ModelRow, type UsageRange, type UsageRecord } from "../../usage/model";
  import Icon from "../primitives/Icon.svelte";
  import TrendChart from "./TrendChart.svelte";

  let {
    row,
    records,
    range,
    now,
    onClose,
  }: { row: ModelRow | null; records: UsageRecord[]; range: UsageRange; now: number; onClose: () => void } = $props();

  const points = $derived(row ? trend(recordsForModel(records, row.model, usage.overrides), range, now, usage.overrides) : []);
  const current = $derived(row ? resolvePrice(row.model, usage.overrides) : null);

  let input = $state("");
  let output = $state("");
  let cacheRead = $state("");
  let cacheWrite = $state("");
  let mapTo = $state("");
  let error = $state<string | null>(null);
  let saved = $state(false);

  // Seed the form whenever a different model opens.
  let seededFor: string | null = null;
  $effect(() => {
    const model = row?.model ?? null;
    if (model === seededFor) return;
    seededFor = model;
    if (!model) return;
    const o = usage.overrides[model];
    const p = resolvePrice(model, usage.overrides).price;
    const fmt = (v: number | null | undefined) => (v == null ? "" : String(v));
    input = fmt(o?.inputPerM ?? p?.inputPerM);
    output = fmt(o?.outputPerM ?? p?.outputPerM);
    cacheRead = fmt(o?.cacheReadPerM ?? p?.cacheReadPerM);
    cacheWrite = fmt(o?.cacheWritePerM ?? p?.cacheWritePerM);
    mapTo = o?.mapTo ?? "";
    error = null;
    saved = false;
  });

  function parse(v: string, field: string, required: boolean): number | null {
    const t = v.trim();
    if (!t) {
      if (required) throw new Error(i18n.t("usage.price.required", { field }));
      return null;
    }
    const num = Number(t);
    if (!Number.isFinite(num) || num < 0) throw new Error(i18n.t("usage.price.invalid", { field }));
    return num;
  }

  function save(e: SubmitEvent): void {
    e.preventDefault();
    if (!row) return;
    error = null;
    try {
      const target = mapTo.trim();
      if (target && !/^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$/.test(target)) throw new Error(i18n.t("usage.price.mapInvalid"));
      if (target === row.model) throw new Error(i18n.t("usage.price.mapSelf"));
      usage.setOverride(row.model, {
        // A pure Map to needs no rates of its own (the target's price applies).
        inputPerM: parse(input, i18n.t("usage.price.inputRate"), !target),
        outputPerM: parse(output, i18n.t("usage.price.outputRate"), !target),
        cacheReadPerM: parse(cacheRead, i18n.t("usage.price.cacheReadRate"), false),
        cacheWritePerM: parse(cacheWrite, i18n.t("usage.price.cacheWriteRate"), false),
        mapTo: target || null,
      });
      saved = true;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  function resetAuto(): void {
    if (!row) return;
    usage.resetOverride(row.model);
    seededFor = null;
    saved = false;
  }
</script>

<Dialog.Root open={row !== null} onOpenChange={(o) => !o && onClose()}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="fixed top-0 end-0 z-50 flex h-full w-[420px] max-w-[94vw] flex-col border-s border-line bg-pop shadow-pop" data-testid="model-drawer">
      {#if row}
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <Dialog.Title class="min-w-0 flex-1">
            <span class="block text-2xs text-faint">{row.providers.join(" · ")}</span>
            <span class="block truncate font-mono text-sm font-semibold" dir="ltr">{row.model}</span>
          </Dialog.Title>
          <Dialog.Close class="icon-btn" aria-label={i18n.t("usage.model.close")}><Icon name="x" size={15} /></Dialog.Close>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-[13px]">
          <div class="grid grid-cols-3 gap-2">
            <div class="rounded-lg bg-surface-2 p-2"><p class="text-2xs text-faint">{i18n.t("usage.tokens")}</p><p class="font-semibold tabular-nums">{fmtTokens(row.tokens)}</p></div>
            <div class="rounded-lg bg-surface-2 p-2"><p class="text-2xs text-faint">{i18n.t("usage.cacheHit")}</p><p class="font-semibold tabular-nums" data-testid="model-cache-hit">{fmtPct(row.cacheHitRate)}</p></div>
            <div class="rounded-lg bg-surface-2 p-2"><p class="text-2xs text-faint">{i18n.t("usage.perMillionTokens")}</p><p class="font-semibold tabular-nums" data-testid="model-cost-per-m">{row.costPerM === null ? i18n.t("usage.source.unpriced") : fmtUsd(row.costPerM)}</p></div>
          </div>
          {#if row.mappedFrom.length}<p class="mt-2 text-xs text-faint">{i18n.t("usage.model.includes", { models: i18n.ltr(row.mappedFrom.join(", ")) })}</p>{/if}
          <div class="mt-3"><TrendChart {points} label={i18n.t("usage.model.trend", { model: row.model })} /></div>

          <form class="mt-4 rounded-xl border border-line p-3" onsubmit={save} aria-label={i18n.t("usage.price.for", { model: row.model })}>
            <div class="mb-2 flex items-center gap-2">
              <h4 class="text-[13px] font-semibold">{i18n.t("usage.price.title")}</h4>
              <span class="chip !h-5 text-2xs {current?.source === 'custom' ? 'border-accent/50 text-accent-2' : current?.source === 'unpriced' ? 'border-warn/40 text-warn' : ''}">{current ? i18n.t(`usage.source.${current.source}`) : "—"}</span>
            </div>
            <p class="mb-2 text-2xs text-faint">{i18n.t("usage.price.help")}</p>
            <div class="grid grid-cols-2 gap-2">
              <label class="text-2xs text-muted">{i18n.t("usage.tokens.input")}<input class="field mt-0.5" inputmode="decimal" dir="ltr" bind:value={input} aria-label={i18n.t("usage.price.inputLabel")} /></label>
              <label class="text-2xs text-muted">{i18n.t("usage.tokens.output")}<input class="field mt-0.5" inputmode="decimal" dir="ltr" bind:value={output} aria-label={i18n.t("usage.price.outputLabel")} /></label>
              <label class="text-2xs text-muted">{i18n.t("usage.tokens.cacheRead")}<input class="field mt-0.5" inputmode="decimal" dir="ltr" bind:value={cacheRead} placeholder={i18n.t("usage.price.sameAsInput")} aria-label={i18n.t("usage.price.cacheReadLabel")} /></label>
              <label class="text-2xs text-muted">{i18n.t("usage.tokens.cacheWrite")}<input class="field mt-0.5" inputmode="decimal" dir="ltr" bind:value={cacheWrite} placeholder={i18n.t("usage.price.sameAsInput")} aria-label={i18n.t("usage.price.cacheWriteLabel")} /></label>
            </div>
            <label class="mt-2 block text-2xs text-muted">{i18n.t("usage.price.mapTo")}
              <input class="field mt-0.5 font-mono" dir="ltr" bind:value={mapTo} placeholder={i18n.t("usage.price.mapPlaceholder")} aria-label={i18n.t("usage.price.mapLabel")} spellcheck="false" />
            </label>
            <p class="mt-1 text-2xs text-faint">{i18n.t("usage.price.mapHelp")}</p>
            {#if error}<p class="mt-2 text-xs text-danger" role="alert">{error}</p>{/if}
            {#if saved && !error}<p class="mt-2 text-xs text-ok" role="status">{i18n.t("usage.price.saved")}</p>{/if}
            <div class="mt-3 flex gap-2">
              <button type="submit" class="btn btn-sm btn-primary">{i18n.t("usage.price.save")}</button>
              <button type="button" class="btn btn-sm btn-ghost" onclick={resetAuto} disabled={!usage.overrides[row.model]}>{i18n.t("usage.price.resetAuto")}</button>
            </div>
          </form>
        </div>
      {/if}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
