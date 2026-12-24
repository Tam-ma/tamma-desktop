<!--
  Daily (hourly for 24h) usage trend: token bars with the estimated cost line
  on top. Pure inline SVG (no chart library), scales to its container.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { fmtTokens, fmtUsd, type TrendPoint } from "../../usage/model";

  let { points, label = undefined, height = 120 }: { points: TrendPoint[]; label?: string | undefined; height?: number } = $props();
  const W = 600;
  const maxTokens = $derived(Math.max(1, ...points.map((p) => p.tokens)));
  const maxCost = $derived(Math.max(0.0001, ...points.map((p) => p.cost)));
  const bw = $derived(points.length ? W / points.length : W);
  const line = $derived(
    points.map((p, i) => `${i === 0 ? "M" : "L"}${(i + 0.5) * bw},${height - 4 - (p.cost / maxCost) * (height - 14)}`).join(" "),
  );
  const totalTokens = $derived(points.reduce((t, p) => t + p.tokens, 0));
  let hover = $state<number | null>(null);
  const hovered = $derived(hover === null ? null : (points[hover] ?? null));
</script>

<figure class="m-0" data-testid="trend-chart">
  <figcaption class="mb-1 flex items-center gap-3 text-2xs text-faint">
    <span class="flex items-center gap-1"><span class="inline-block size-2 rounded-sm bg-accent/60"></span>{i18n.t("usage.tokens")}</span>
    <span class="flex items-center gap-1"><span class="inline-block h-0.5 w-3 bg-steer"></span>{i18n.t("usage.estCost")}</span>
    <span class="ms-auto tabular-nums">
      {#if hovered}{i18n.t("usage.trend.point", { label: hovered.label, tokens: fmtTokens(hovered.tokens), cost: fmtUsd(hovered.cost) })}{:else}{i18n.t("usage.trend.total", { tokens: fmtTokens(totalTokens) })}{/if}
    </span>
  </figcaption>
  <svg viewBox="0 0 {W} {height}" preserveAspectRatio="none" class="block h-[120px] w-full" style="direction: ltr" role="img" aria-label={i18n.t("usage.trend.chart", { label: label ?? i18n.t("usage.trend.title"), count: points.length })}>
    {#each points as p, i (p.key)}
      <rect
        x={i * bw + bw * 0.15}
        y={height - 2 - (p.tokens / maxTokens) * (height - 12)}
        width={bw * 0.7}
        height={Math.max(0, (p.tokens / maxTokens) * (height - 12))}
        rx="1.5"
        class={hover === i ? "fill-accent" : "fill-accent/45"}
        role="presentation"
        onmouseenter={() => (hover = i)}
        onmouseleave={() => (hover = null)}
      />
    {/each}
    <path d={line} fill="none" stroke="var(--color-steer)" stroke-width="1.6" vector-effect="non-scaling-stroke" />
  </svg>
  <div class="mt-0.5 flex justify-between text-2xs text-dim tabular-nums" dir="ltr">
    <span>{points[0]?.label ?? ""}</span><span>{points.at(-1)?.label ?? ""}</span>
  </div>
</figure>
