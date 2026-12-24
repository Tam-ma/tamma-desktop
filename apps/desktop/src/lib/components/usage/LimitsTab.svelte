<!--
  Limits tab: pooled multi-account window cards per provider, the account
  details drawer, the thread context window, the Compatible Model Tiers
  failover chain and the subscription / failover trail detail (including the
  PROVIDER.QUOTA.RECOVERED switch-back indicator).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import ProvidersDashboard from "../views/ProvidersDashboard.svelte";
  import Icon from "../primitives/Icon.svelte";
  import AccountDrawer from "./AccountDrawer.svelte";
  import ContextBar from "./ContextBar.svelte";
  import FailoverChain from "./FailoverChain.svelte";
  import PoolCard from "./PoolCard.svelte";

  let { now }: { now: number } = $props();
  let openAccount = $state<string | null>(null);
  const account = $derived(openAccount ? (usage.accounts.find((a) => a.id === openAccount) ?? null) : null);
</script>

<div class="flex flex-col gap-4" data-testid="limits-tab">
  {#if usage.pools.length === 0}
    <div class="flex flex-col items-center gap-2.5 rounded-xl border border-dashed border-line p-6 text-center text-[13px] text-muted">
      <p>{i18n.t("limits.empty")}</p>
      <button type="button" class="btn btn-sm btn-primary" onclick={() => ui.showSettings("providers", "accounts")}>
        <Icon name="plus" size={13} />{i18n.t("limits.configure")}
      </button>
    </div>
  {:else}
    <div class="grid gap-3 lg:grid-cols-2" data-testid="pool-grid">
      {#each usage.pools as pool (pool.provider)}
        <PoolCard {pool} {now} onAccount={(id) => (openAccount = id)} />
      {/each}
    </div>
  {/if}
  <p class="-mt-2 text-2xs text-faint">
    {i18n.t("limits.legend")}
  </p>
  {#if daemon.state.context}
    <section class="rounded-xl border border-line bg-surface-2 p-3.5" aria-label={i18n.t("limits.context.thread")}><ContextBar context={daemon.state.context} /></section>
  {/if}
  <FailoverChain {now} />
  <ProvidersDashboard />
</div>

<AccountDrawer {account} {now} onClose={() => (openAccount = null)} />
