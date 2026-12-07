<!--
  Honest usage meter: `null` renders hatched "unknown", never a fake zero.
  Amber at ≥ 90 %, red at ≥ 95 %.
-->
<script lang="ts">
  let { label, pct, detail = "", testId = undefined }: { label: string; pct: number | null; detail?: string; testId?: string } = $props();
  const toneFor = (value: number): string => (value >= 95 ? "bg-danger" : value >= 90 ? "bg-warn" : "bg-fg");
</script>

<div class="min-w-0" data-testid={testId}>
  <div class="mb-1 flex items-baseline justify-between gap-2 text-xs">
    <span class="text-muted">{label}</span>
    <span class="font-mono font-medium tabular-nums">{pct === null ? "unknown" : `${pct}%`}</span>
  </div>
  <div
    class="relative h-1.5 overflow-hidden rounded-full bg-meter"
    role="meter"
    aria-label={label}
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={pct ?? undefined}
    aria-valuetext={pct === null ? "unknown" : `${pct}%`}
  >
    {#if pct === null}
      <span class="absolute inset-0 bg-[repeating-linear-gradient(45deg,transparent_0_4px,var(--color-bg)_4px_8px)]"></span>
    {:else}
      <span class="absolute inset-y-0 left-0 rounded-full {toneFor(pct)}" style:width="{pct}%"></span>
    {/if}
  </div>
  {#if detail}<p class="mt-1 truncate text-2xs text-muted">{detail}</p>{/if}
</div>
