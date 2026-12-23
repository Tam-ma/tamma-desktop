<!--
  Usage page: every recorded turn (agents, Tamma's own turns, Tamma AI steps
  and quick decisions) summed by role, agent, account, project, model, day or
  week, at the API-equivalent prices stored with each turn. Turns that left a
  token kind unreported are counted, never shown as 0. The same totals feed
  the run summary and are ready for the Activity view.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { daemon } from "../../stores/daemon.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { fmtTokens } from "../../usage/model";
  import { fmtTotalsCost, reportedTokens, roleLabel, type TotalsDimension, type TotalsResult, type TurnTotals } from "../../usage/turn-costs";

  let { since = null }: { since?: number | null } = $props();

  const GROUPS: readonly TotalsDimension[] = ["role", "account", "project", "agent", "model", "day", "week"];
  let group = $state<TotalsDimension>("role");
  let result = $state<TotalsResult | null>(null);
  let failed = $state(false);
  // Re-read when new turns land (the projection appends one usage row per turn), debounced so
  // a burst of turns costs one read; the first read and grouping changes are immediate.
  const turnsSeen = $derived(daemon.state.usage.length);
  const REREAD_MS = 2_000;
  let lastQuery = "";

  $effect(() => {
    void turnsSeen;
    const query = { group_by: [group], ...(since !== null ? { since_ms: since } : {}) };
    const key = JSON.stringify(query);
    const delay = key === lastQuery ? REREAD_MS : 0;
    lastQuery = key;
    let live = true;
    const timer = setTimeout(() => {
      usage
        .turnTotals(query)
        .then((r) => {
          if (live) {
            result = r;
            failed = false;
          }
        })
        .catch(() => {
          if (live) failed = true;
        });
    }, delay);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  });

  const rows = $derived<TurnTotals[]>(result?.groups[group] ?? []);
  const t = (key: MessageKey) => i18n.t(key);
  const projectName = (id: string) => daemon.state.projects.find((p) => p.id === id)?.name ?? id;
  function label(key: string): string {
    if (key === "none") return i18n.t("turnCosts.none");
    if (group === "role") return roleLabel(key, t);
    if (group === "project") return projectName(key);
    return key;
  }
  const unreported = (r: TurnTotals) => r.inputNotReported + r.outputNotReported;
</script>

<section class="rounded-xl border border-line bg-surface-2" aria-label={i18n.t("turnCosts.title")} data-testid="turn-costs">
  <div class="flex flex-wrap items-baseline gap-2 px-3 pt-3">
    <h3 class="text-[13px] font-semibold">{i18n.t("turnCosts.title")}</h3>
    {#if result}
      <span class="text-2xs text-faint tabular-nums" data-testid="turn-costs-total">
        {fmtTokens(reportedTokens(result.total))} · {fmtTotalsCost(result.total, false)}
      </span>
    {/if}
  </div>
  <p class="px-3 text-2xs text-faint">{i18n.t("turnCosts.subtitle")}</p>
  <div class="mt-2 flex flex-wrap gap-1 px-3" role="tablist" aria-label={i18n.t("turnCosts.title")}>
    {#each GROUPS as g (g)}
      <button
        type="button"
        role="tab"
        aria-selected={group === g}
        class="btn btn-sm {group === g ? 'btn-primary' : ''}"
        onclick={() => (group = g)}
        data-testid="turn-costs-group"
        data-group={g}
      >{i18n.t(`turnCosts.group.${g}` as MessageKey)}</button>
    {/each}
  </div>
  {#if failed}
    <p class="px-3 py-4 text-xs text-faint">{i18n.t("turnCosts.unavailable")}</p>
  {:else if result && result.total.turns === 0}
    <p class="px-3 py-4 text-xs text-faint" data-testid="turn-costs-empty">{i18n.t("turnCosts.empty")}</p>
  {:else if result}
    <div class="overflow-x-auto">
      <table class="mt-2 w-full min-w-[560px] text-xs">
        <thead class="text-left text-2xs text-faint">
          <tr class="border-b border-line">
            <th class="px-3 py-1.5 font-normal">{i18n.t(`turnCosts.group.${group}` as MessageKey)}</th>
            <th class="px-2 py-1.5 text-right font-normal">{i18n.t("turnCosts.col.turns")}</th>
            <th class="px-2 py-1.5 text-right font-normal">{i18n.t("turnCosts.col.tokens")}</th>
            <th class="px-2 py-1.5 text-right font-normal">{i18n.t("turnCosts.col.unreported")}</th>
            <th class="px-3 py-1.5 text-right font-normal">{i18n.t("turnCosts.col.cost")}</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as r (r.key)}
            <tr class="border-b border-line last:border-0" data-testid="turn-costs-row" data-key={r.key}>
              <td class="px-3 py-1.5">{label(r.key)}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{r.turns.toLocaleString()}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{fmtTokens(reportedTokens(r))}</td>
              <td class="px-2 py-1.5 text-right tabular-nums">{unreported(r) ? unreported(r).toLocaleString() : "—"}</td>
              <td class="px-3 py-1.5 text-right tabular-nums">{fmtTotalsCost(r, true)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if result.total.sessionBaselineUnknownTurns > 0}
      <p class="px-3 pt-1 text-2xs text-warn" data-testid="turn-costs-session-unknown">{i18n.t("runCost.sessionUnknown")}</p>
    {/if}
    {#if result.total.includesInterruptedTurns > 0}
      <p class="px-3 pt-1 text-2xs text-faint" data-testid="turn-costs-includes-interrupted">{i18n.t("runCost.includesInterrupted")}</p>
    {/if}
    {#if result.total.sessionChangedTurns > 0}
      <p class="px-3 pt-1 text-2xs text-faint" data-testid="turn-costs-session-changed">{i18n.t("runCost.sessionChanged")}</p>
    {/if}
    {#if result.total.unpricedModels.length > 0}
      <p class="px-3 pt-1 text-2xs text-warn" data-testid="turn-costs-unpriced">{i18n.t("turnCosts.unpriced", { models: result.total.unpricedModels.join(", ") })}</p>
    {/if}
    {#if result.total.priceTableVersions.length > 0}
      <!-- The versions the summed records were priced with (never re-priced). -->
      <p class="px-3 pb-3 pt-1 text-2xs text-faint" data-testid="turn-costs-versions">{i18n.t("turnCosts.priceTable", { version: result.total.priceTableVersions.join(", ") })}</p>
    {/if}
  {/if}
</section>
