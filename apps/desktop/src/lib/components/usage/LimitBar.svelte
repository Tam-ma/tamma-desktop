<!--
  One account's limits in a line: a usage bar, "resets Tue 23:39" in local time, a
  "Nearly used up" badge at 90% and "Out until <date time>" when the account is used up.
  When the account has not reported its usage, it says so plainly.
  Used in Settings (account cards), the Usage page and the message-box model picker.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatResetTime, type AccountLimit } from "../../usage/limits";

  let { limit, compact = false, now = Date.now() }: { limit: AccountLimit | null | undefined; compact?: boolean; now?: number } = $props();

  const level = $derived(limit?.state ?? "unknown");
  const pct = $derived(limit?.usedPct == null ? null : Math.round(limit.usedPct));
  const when = $derived(limit?.resetsAt ? formatResetTime(limit.resetsAt, now) : null);
  const estimated = $derived(limit?.source === "estimated");
  const windowLabel = $derived.by(() => {
    const w = limit?.window;
    if (w === "5h") return i18n.t("limits.window.5h");
    if (w === "daily") return i18n.t("limits.window.daily");
    if (w === "weekly") return i18n.t("limits.window.weekly");
    if (w === "monthly") return i18n.t("limits.window.monthly");
    return null;
  });
  const text = $derived.by(() => {
    if (level === "out" && !when && limit?.canAutoCheck === false) return i18n.t("limits.cantTell");
    if (level === "out") return when ? i18n.t("limits.outUntil", { time: when }) : i18n.t("limits.outUnknown");
    if (level === "unknown" || pct === null) return i18n.t("limits.unknown");
    return when ? i18n.t("limits.usedResets", { percent: pct, time: when }) : i18n.t("limits.used", { percent: pct });
  });
  const fill = $derived(level === "out" ? 100 : (pct ?? 0));
  const tone = $derived(level === "out" ? "bg-danger" : level === "near" ? "bg-warn" : "bg-accent");
</script>

<div class="min-w-0 {compact ? 'text-2xs' : 'text-xs'} text-muted" data-testid="limit-bar" data-state={level}>
  <div class="flex items-center gap-2">
    {#if windowLabel && !compact}<span class="shrink-0">{windowLabel}</span>{/if}
    {#if level !== "unknown"}
      <div
        class="h-1.5 min-w-8 flex-1 overflow-hidden rounded-full bg-raised ring-1 ring-border"
        role="meter"
        aria-label={text}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={fill}
      >
        <div class="h-full {tone}" style="width: {fill}%" data-testid="limit-bar-fill"></div>
      </div>
    {/if}
    {#if level === "near"}
      <span class="chip shrink-0 border-warn/40 bg-warn/10 text-warn" data-testid="limit-badge-near">{i18n.t("limits.nearly")}</span>
    {:else if level === "out"}
      <span class="chip shrink-0 border-danger/40 bg-danger/10 text-danger" data-testid="limit-badge-out">{i18n.t("limits.out")}</span>
    {/if}
  </div>
  <p class="{level === 'out' ? 'text-danger' : 'truncate'}" data-testid="limit-text">{estimated && when ? `${text} · ${i18n.t("limits.estimated")}` : text}</p>
  {#if level === "unknown" && !compact}<p class="text-faint">{i18n.t("limits.unknownHint")}</p>{/if}
</div>
