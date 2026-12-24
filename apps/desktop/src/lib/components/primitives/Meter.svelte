<!--
  Honest usage meter: `null` renders hatched "unknown", never a fake zero.
  Amber at ≥ 90 %, red at ≥ 95 %.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  let { label, pct, detail = "", testId = undefined }: { label: string; pct: number | null; detail?: string; testId?: string } = $props();
  const tone = $derived(pct === null ? "" : pct >= 95 ? "bg-danger" : pct >= 90 ? "bg-warn" : "bg-fg");
</script>

<div class="min-w-0" data-testid={testId}>
  <div class="mb-1 flex items-baseline justify-between gap-2 text-xs">
    <span class="text-muted">{label}</span>
    <span class="font-mono font-medium tabular-nums">{pct === null ? i18n.t("common.unknown") : i18n.percent(pct / 100)}</span>
  </div>
  <div
    class="relative h-1.5 overflow-hidden rounded-full bg-meter"
    role="meter"
    aria-label={label}
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={pct ?? undefined}
    aria-valuetext={pct === null ? i18n.t("common.unknown") : i18n.percent(pct / 100)}
  >
    {#if pct === null}
      <span class="absolute inset-0 bg-[repeating-linear-gradient(45deg,transparent_0_4px,var(--color-bg)_4px_8px)]"></span>
    {:else}
      <span class="absolute inset-y-0 start-0 rounded-full {tone}" style:width="{pct}%"></span>
    {/if}
  </div>
  {#if detail}<p class="mt-1 truncate text-2xs text-muted">{detail}</p>{/if}
</div>
