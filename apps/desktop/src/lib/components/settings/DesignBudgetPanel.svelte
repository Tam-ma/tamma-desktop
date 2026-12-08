<!--
  Settings → Automation → Juice budget: per project, how many US dollars the designer may spend on
  Juice designs each calendar month (UTC) without asking, with what is used and left. Only the
  person sets it; tammad refuses agents and the CLI. A card that asked before a design opens
  this page on its own project (`ui.openDesignBudget`).
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { plainText } from "../../text-entry";
  import { parseDesignBudget, readUsd, usd, type DesignBudget } from "../../settings/design-budget";

  const projects = $derived(daemon.state.projects.filter((p) => !p.scratch));
  let projectId = $state<string>(untrack(() => daemon.state.activeProjectId ?? ""));
  let budget = $state<DesignBudget | null>(null);
  let amount = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  const wanted = $derived(readUsd(amount));
  const canSave = $derived(wanted !== null && wanted > 0 && wanted <= (budget?.maxUsd ?? 10_000) && wanted !== budget?.limitUsd);

  function show(next: DesignBudget, id: string): void {
    if (id !== projectId) return;
    budget = next;
    amount = next.limitUsd === null ? "" : next.limitUsd.toFixed(2);
  }

  async function run(id: string, op: Parameters<typeof daemon.call>[0]): Promise<void> {
    if (!id) return;
    busy = true;
    error = null;
    try {
      show(parseDesignBudget(await daemon.call(op)), id);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  // Opened from a card: that card's project, whichever project is active.
  $effect(() => {
    const asked = ui.pendingBudgetProject;
    if (!asked) return;
    ui.pendingBudgetProject = null;
    projectId = asked;
  });
  $effect(() => {
    if (!projectId && projects.length > 0) projectId = projects[0]!.id;
  });
  $effect(() => {
    const id = projectId;
    untrack(() => {
      budget = null;
      void run(id, { op: "governance_design_budget_get", project_id: id });
    });
  });

  const save = (value: number) => run(projectId, { op: "governance_design_budget_set", project_id: projectId, usd: value });
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="settings-design-budget">
  <p class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">{i18n.t("designBudget.intro")}</p>

  {#if projects.length === 0}
    <p class="px-1 text-xs text-muted">{i18n.t("designBudget.noProject")}</p>
  {:else}
    <label class="flex items-center gap-2 px-1 text-xs">
      {i18n.t("designBudget.project")}
      <select class="field max-w-[16rem] text-xs" bind:value={projectId} data-testid="design-budget-project">
        {#each projects as p (p.id)}
          <option value={p.id}>{p.name}</option>
        {/each}
      </select>
    </label>

    <section class="card p-4" aria-label={i18n.t("designBudget.page.label")} data-testid="design-budget-card">
      {#if !budget}
        <p class="text-xs text-muted" role="status">{i18n.t("designBudget.loading")}</p>
      {:else}
        <p class="text-xs" data-testid="design-budget-status">
          {#if budget.limitUsd === null}
            {i18n.t("designBudget.none")}
            {#if budget.designs > 0}{i18n.t("designBudget.usedNoBudget", { used: usd(budget.usedUsd), designs: budget.designs })}{/if}
          {:else}
            {i18n.t("designBudget.used", { used: usd(budget.usedUsd), limit: usd(budget.limitUsd), designs: budget.designs })}
            {i18n.t(budget.state === "used_up" ? "designBudget.usedUp" : "designBudget.remaining", { remaining: usd(budget.remainingUsd ?? 0), date: budget.resetsOn })}
          {/if}
          {#if budget.perDesignUsd !== null}
            <span class="block text-muted" data-testid="design-budget-price">{i18n.t("designBudget.price", { price: usd(budget.perDesignUsd) })}</span>
          {/if}
        </p>
        <form class="mt-3 flex flex-wrap items-center gap-2" onsubmit={(e) => { e.preventDefault(); if (canSave && wanted !== null) void save(wanted); }}>
          <label class="flex items-center gap-2 text-xs">
            {i18n.t("designBudget.amount")}
            <span class="flex items-center gap-1" dir="ltr">$<input {...plainText} class="field w-28 text-xs" type="text" inputmode="decimal" maxlength="8" bind:value={amount} data-testid="design-budget-usd" /></span>
          </label>
          <button type="submit" class="btn btn-sm" disabled={!canSave || busy} data-testid="design-budget-save">{i18n.t("designBudget.save")}</button>
          {#if budget.limitUsd !== null}
            <button type="button" class="btn btn-sm" disabled={busy} data-testid="design-budget-off" onclick={() => void save(0)}>{i18n.t("designBudget.turnOff")}</button>
          {/if}
        </form>
      {/if}
      {#if error}<p class="mt-2 text-xs text-danger" role="alert" data-testid="design-budget-error">{error}</p>{/if}
    </section>
  {/if}
</div>
