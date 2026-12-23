<!--
  Providers & Quotas (D6-4 / D9-4 AC2). Every personal subscription with three
  honest usage tiers — Live (provider-reported), Passive (inferred from local
  logs) and Plan Cap — plus Compatible Model Tiers and the failover trail,
  including the PROVIDER.QUOTA.RECOVERED auto switch-back.
-->
<script lang="ts">
  import { providerLabel } from "../../usage/model";
  import { FAILOVER_REASON_LABEL, modelLabel } from "../../config/studio";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { AccountStatus, FailoverEntry, ProviderAccount } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatAccountDisplayName } from "../../stores/projection";
  import { ui } from "../../stores/ui.svelte";
  import { isCrossCompanyRecovery, isDifferentCompanySwitch } from "../../usage/handoff";
  import Icon from "../primitives/Icon.svelte";
  import Meter from "../primitives/Meter.svelte";

  const accounts = $derived(daemon.state.accounts);
  const trail = $derived(daemon.state.failover.slice().reverse());
  const lastRecovery = $derived(trail.find((f) => isCrossCompanyRecovery(f, accounts)) ?? null);
  const autoReturn = $derived(daemon.state.config.switching.autoReturnOnRecovery);
  const threshold = $derived(daemon.state.config.switching.failoverAtPct);
  const switchReasonLabel = (f: FailoverEntry) =>
    f.reason === "recovered" && !isDifferentCompanySwitch(f.from, f.to, accounts)
      ? i18n.t("switcher.sameCompanySwitch")
      : FAILOVER_REASON_LABEL[f.reason];

  const STATUS: Record<AccountStatus, { label: string; cls: string }> = {
    active: { label: "Active", cls: "border-ok/40 bg-ok/10 text-ok" },
    standby: { label: "Standby", cls: "text-muted" },
    exhausted: { label: "Exhausted", cls: "border-danger/40 bg-danger/10 text-danger" },
    cooldown: { label: "Cooling down", cls: "border-warn/40 bg-warn/10 text-warn" },
  };

  const name = (id: string) => {
    const a = accounts.find((x) => x.id === id);
    return a ? formatAccountDisplayName(providerLabel(a.provider), a.account) || id : id;
  };
  const time = (t: number | null) => (t === null ? "—" : new Date(t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }));
  const ago = (t: number | null) => {
    if (t === null) return "never observed";
    const m = Math.max(0, Math.round((Date.now() - t) / 60_000));
    return m < 1 ? "just now" : m < 60 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
  };
  const capPct = (a: ProviderAccount) => (a.planCap ? Math.min(100, Math.round((a.planCap.used / a.planCap.cap) * 100)) : null);
  const tiersFor = (a: ProviderAccount) => daemon.state.tiers.filter((t) => t.models.some((m) => a.models.includes(m)));
</script>

<div class="flex flex-col gap-5" data-testid="providers-dashboard">
  <!-- Summary strip -->
  <div class="grid gap-3 sm:grid-cols-3">
    <div class="card p-3">
      <p class="eyebrow">Active account</p>
      <p class="mt-1 text-sm font-semibold">{daemon.activeAccount ? name(daemon.activeAccount.id) : "None reported"}</p>
    </div>
    <div class="card p-3">
      <p class="eyebrow">When one runs out</p>
      <p class="mt-1 text-sm"><span class="font-semibold">at {threshold}%</span> · {autoReturn ? "auto switch-back on" : "manual switch-back"}</p>
    </div>
    <div class="card p-3" data-testid="recovery-indicator">
      <p class="eyebrow">Switch-back</p>
      {#if lastRecovery}
        <p class="mt-1 flex items-center gap-1.5 text-sm text-ok"><Icon name="swap" size={14} />{i18n.t("status.recovered", { to: name(lastRecovery.to) })} · {time(lastRecovery.at)}</p>
        <p class="text-2xs text-muted">PROVIDER.QUOTA.RECOVERED</p>
      {:else}
        <p class="mt-1 text-sm text-muted">No recovery yet</p>
      {/if}
    </div>
  </div>

  <!-- Accounts -->
  <section aria-label="Accounts">
    <div class="mb-2 flex items-center justify-between">
      <h2 class="text-sm font-semibold">Subscriptions</h2>
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.showSettings("ai-accounts", "fallback")}><Icon name="settings" size={13} />What happens when one runs out</button>
    </div>
    {#if accounts.length === 0}
      <div class="card p-6 text-center text-sm text-muted">
        {daemon.isLive ? "No provider accounts have reported in yet." : "No provider accounts configured."}
      </div>
    {:else}
      <div class="grid gap-3 md:grid-cols-2">
        {#each accounts as a (a.id)}
          <article class="card flex flex-col gap-3 p-4 {a.status === 'active' ? 'ring-1 ring-ok/40' : ''}" data-testid="account-{a.id}" aria-label="{providerLabel(a.provider)} {a.account}">
            <div class="flex items-start gap-3">
              <span class="flex size-9 items-center justify-center rounded-lg bg-raised text-sm font-bold">{a.provider.slice(0, 1)}</span>
              <div class="min-w-0 flex-1">
                <p class="truncate text-sm font-semibold">{providerLabel(a.provider)} {a.account}</p>
                <p class="truncate text-xs text-muted">{a.plan || "plan unknown"}</p>
              </div>
              <span class="chip {STATUS[a.status].cls}">{STATUS[a.status].label}</span>
            </div>
            <div class="grid grid-cols-3 gap-3">
              <Meter label="Live" pct={a.live.pct} detail={a.live.resetsAt ? `resets ${time(a.live.resetsAt)}` : ago(a.live.observedAt)} testId="meter-live-{a.id}" />
              <Meter label="Passive" pct={a.passive.pct} detail={ago(a.passive.observedAt)} />
              <Meter label="Plan cap" pct={capPct(a)} detail={a.planCap ? `${a.planCap.used.toLocaleString()} / ${a.planCap.cap.toLocaleString()} ${a.planCap.unit}` : "not published"} />
            </div>
            <div class="flex flex-wrap items-center gap-1.5 border-t border-line pt-3">
              {#each tiersFor(a) as t (t.id)}
                <span class="chip text-2xs text-muted"><Icon name="layers" size={11} />{t.label}</span>
              {/each}
              {#each a.models as m (m)}
                <span class="chip bg-surface-2 text-2xs">{modelLabel(m)}</span>
              {/each}
            </div>
          </article>
        {/each}
      </div>
    {/if}
  </section>

  <div class="grid gap-4 lg:grid-cols-2">
    <!-- Tiers -->
    <section class="card p-4" aria-label="Compatible model tiers">
      <h2 class="mb-1 flex items-center gap-2 text-sm font-semibold"><Icon name="layers" size={15} class="text-faint" />Compatible Model Tiers</h2>
      <p class="mb-3 text-xs text-muted">Models the router may swap within a tier before falling to the next priority.</p>
      {#each daemon.state.tiers as tier (tier.id)}
        <div class="mb-3 last:mb-0">
          <p class="mb-1.5 text-xs font-medium">{tier.label}</p>
          <div class="flex flex-wrap gap-1.5">
            {#each tier.models as m (m)}
              {@const served = accounts.filter((a) => a.models.includes(m))}
              <span class="chip {served.some((a) => a.status === 'active') ? 'border-ok/40 text-ok' : served.length ? '' : 'text-faint line-through'}" title={served.length ? `served by ${served.map((a) => name(a.id)).join(", ")}` : "no account serves this model"}>
                {modelLabel(m)}<span class="text-2xs text-muted">×{served.length}</span>
              </span>
            {/each}
          </div>
        </div>
      {:else}
        <p class="text-xs text-muted">No tiers discovered yet.</p>
      {/each}
    </section>

    <!-- Failover trail -->
    <section class="card p-4" aria-label="Account switches" data-testid="failover-trail">
      <h2 class="mb-3 flex items-center gap-2 text-sm font-semibold"><Icon name="swap" size={15} class="text-faint" />Account switches</h2>
      {#if trail.length === 0}
        <p class="text-xs text-muted">No account switches — every task ran on its first choice.</p>
      {:else}
        <ol class="relative ml-1.5 space-y-3 border-l border-line pl-4">
          {#each trail as f (f.id)}
            <li class="relative text-xs">
              <span class="absolute top-1 -left-[21px] size-2.5 rounded-full ring-2 ring-surface {isCrossCompanyRecovery(f, accounts) ? 'bg-ok' : f.reason === 'exhausted' ? 'bg-danger' : 'bg-warn'}"></span>
              <p class="font-medium">{name(f.from)} <Icon name="arrowRight" size={11} class="inline text-muted" /> {name(f.to)}</p>
              <p class="text-muted">{switchReasonLabel(f)}{f.task ? ` · ${f.task}` : ""} · {time(f.at)}</p>
            </li>
          {/each}
        </ol>
      {/if}
    </section>
  </div>
</div>
