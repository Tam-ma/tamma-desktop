<!--
  Run summary usage line, shown beside the Tam stamp on the completion card:
  total tokens and API-equivalent cost for every turn of the run (Tamma's own
  turns included), with a per-role breakdown. Read once per run from
  `provider.usage.totals`; numbers are stored records, never re-priced.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { fmtTokens, fmtUsd } from "../../usage/model";
  import { costAllUnknown, costIncomplete, fmtTotalsCost, hasUnreported, reportedTokens, roleLabel, type TotalsResult } from "../../usage/turn-costs";

  let { runId }: { runId: string } = $props();

  let result = $state<TotalsResult | null>(null);
  let failed = $state(false);

  // An approvals poll can replace the virtual row without changing the completed run.
  const completedRunId = $derived(runId);
  $effect(() => {
    const id = completedRunId;
    let live = true;
    result = null;
    failed = false;
    usage
      .turnTotals({ run_id: id, group_by: ["role"] })
      .then((r) => {
        if (live) result = r;
      })
      .catch(() => {
        if (live) failed = true;
      });
    return () => {
      live = false;
    };
  });

  const roles = $derived(result?.groups.role ?? []);
  const t = (key: Parameters<typeof i18n.t>[0]) => i18n.t(key);
</script>

{#if result && !failed}
  <div class="flex flex-col gap-1 text-muted" aria-label={i18n.t("runCost.label")} data-testid="run-cost">
    {#if result.total.turns === 0}
      <p class="text-2xs text-faint">{i18n.t("runCost.none")}</p>
    {:else}
      <p class="text-xs tabular-nums" data-testid="run-cost-summary">
        <!-- A turn whose cost is unknown never shows as $0.00. -->
        {#if costAllUnknown(result.total)}
          {i18n.t("runCost.summaryUnknown", { tokens: fmtTokens(reportedTokens(result.total)) })}
        {:else if costIncomplete(result.total)}
          {i18n.t("runCost.summaryPartial", { tokens: fmtTokens(reportedTokens(result.total)), cost: fmtUsd(result.total.costUsd) })}
        {:else}
          {i18n.t("runCost.summary", { tokens: fmtTokens(reportedTokens(result.total)), cost: fmtUsd(result.total.costUsd) })}
        {/if}
        · {i18n.t("runCost.turns", { count: result.total.turns })}
      </p>
      {#if roles.length > 1 || (roles[0] && roles[0].key !== "agent")}
        <ul class="flex flex-wrap gap-1.5" data-testid="run-cost-roles">
          {#each roles as r (r.key)}
            <li class="chip !h-5 text-2xs tabular-nums" data-role={r.key}>{roleLabel(r.key, t)} · {fmtTotalsCost(r)}</li>
          {/each}
        </ul>
      {/if}
      {#if result.total.sessionBaselineUnknownTurns > 0}
        <p class="text-2xs text-faint" data-testid="run-cost-session-unknown">{i18n.t("runCost.sessionUnknown")}</p>
      {/if}
      {#if result.total.includesInterruptedTurns > 0}
        <p class="text-2xs text-faint" data-testid="run-cost-includes-interrupted">{i18n.t("runCost.includesInterrupted")}</p>
      {/if}
      {#if result.total.sessionChangedTurns > 0}
        <p class="text-2xs text-faint" data-testid="run-cost-session-changed">{i18n.t("runCost.sessionChanged")}</p>
      {/if}
      {#if result.total.priceUnknownTurns > 0}
        <p class="text-2xs text-faint" data-testid="run-cost-unpriced">{i18n.t("runCost.priceUnknown")}</p>
      {/if}
      {#if hasUnreported(result.total)}
        <p class="text-2xs text-faint" data-testid="run-cost-unreported">{i18n.t("runCost.someMissing")}</p>
      {:else if result.total.estimatedTurns > 0}
        <p class="text-2xs text-faint">{i18n.t("runCost.estimated")}</p>
      {/if}
    {/if}
  </div>
{/if}
