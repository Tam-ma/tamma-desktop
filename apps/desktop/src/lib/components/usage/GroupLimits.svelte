<!--
  Limits shared by a group of models (Antigravity reports one set for its Gemini models and one
  for its Claude and GPT models): a bar per window with how much is left and when it resets.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatResetTime, limitGroups, windowName, type LimitWindow } from "../../usage/limits";

  let { windows, now = Date.now() }: { windows: readonly LimitWindow[]; now?: number } = $props();
  const groups = $derived(limitGroups(windows));

  const left = (usedPct: number) => Math.round(100 - usedPct);
  const text = (w: LimitWindow) => {
    if (w.usedPct === null) return i18n.t("limits.unknown");
    const percent = i18n.t("limits.group.left", { percent: left(w.usedPct) });
    if (w.resetsAt === null) {
      // agy gives no reset time for a window that hasn't been used yet.
      return w.usedPct === 0 ? `${percent} · ${i18n.t("limits.group.noResetPending")}` : `${percent} · ${i18n.t("limits.noReset")}`;
    }
    const time = formatResetTime(w.resetsAt, now);
    return w.usedPct >= 100 ? i18n.t("limits.outUntil", { time }) : `${percent} · ${i18n.t("limits.reset", { time })}`;
  };
  const tone = (usedPct: number) => (usedPct >= 100 ? "bg-danger" : usedPct >= 90 ? "bg-warn" : "bg-accent");
</script>

{#each groups as g (g.name)}
  <section class="space-y-1" data-testid="limit-group" aria-label={g.name}>
    <p class="font-medium text-fg">{g.name}</p>
    {#each g.windows as w (w.id)}
      <div class="flex items-center gap-2" data-testid="limit-group-window" data-kind={w.kind}>
        <span class="w-16 shrink-0">{windowName(w)}</span>
        {#if w.usedPct !== null}
          <div
            class="h-1.5 min-w-8 max-w-32 flex-1 overflow-hidden rounded-full bg-raised ring-1 ring-border"
            role="meter"
            aria-label="{g.name}, {windowName(w)}: {text(w)}"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={left(w.usedPct)}
          >
            <div class="h-full {tone(w.usedPct)}" style="width: {left(w.usedPct)}%" data-testid="limit-group-fill"></div>
          </div>
        {/if}
        <span class={(w.usedPct ?? 0) >= 100 ? "text-danger" : ""} data-testid="limit-group-text">{text(w)}</span>
      </div>
    {/each}
  </section>
{/each}
