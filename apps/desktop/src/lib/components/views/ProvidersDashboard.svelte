<!--
  Providers & Quotas (D6-4 / D9-4 AC2). Every personal subscription with three
  honest usage tiers — Live (provider-reported), Passive (inferred from local
  logs) and Plan Cap — plus Compatible Model Tiers and the failover trail,
  including the PROVIDER.QUOTA.RECOVERED auto switch-back.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { FAILOVER_REASON_LABEL, modelLabel } from "../../config/studio";
  import type { AccountStatus, ProviderAccount } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatAgo } from "../../usage/limits";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import Meter from "../primitives/Meter.svelte";

  const accounts = $derived(daemon.state.accounts);
  const trail = $derived(daemon.state.failover.slice().reverse());
  const lastRecovery = $derived(trail.find((f) => f.reason === "recovered") ?? null);
  const autoReturn = $derived(daemon.state.config.switching.autoReturnOnRecovery);
  const threshold = $derived(daemon.state.config.switching.failoverAtPct);

  const STATUS_CLASS: Record<AccountStatus, string> = {
    active: "border-ok/40 bg-ok/10 text-ok",
    standby: "text-muted",
    exhausted: "border-danger/40 bg-danger/10 text-danger",
    cooldown: "border-warn/40 bg-warn/10 text-warn",
  };

  const name = (id: string) => {
    const a = accounts.find((x) => x.id === id);
    return a ? `${a.provider} ${a.account}` : id;
  };
  const time = (t: number | null) => (t === null ? "—" : i18n.time(t));
  const ago = (t: number | null) => (t === null ? i18n.t("accounts.neverSeen") : formatAgo(Math.max(0, Date.now() - t)));
  const capPct = (a: ProviderAccount) => (a.planCap ? Math.min(100, Math.round((a.planCap.used / a.planCap.cap) * 100)) : null);
  const tiersFor = (a: ProviderAccount) => daemon.state.tiers.filter((t) => t.models.some((m) => a.models.includes(m)));
</script>

<div class="flex flex-col gap-5" data-testid="providers-dashboard">
  <!-- Summary strip -->
  <div class="grid gap-3 sm:grid-cols-3">
    <div class="card p-3">
      <p class="eyebrow">{i18n.t("accounts.active")}</p>
      <p class="mt-1 text-sm font-semibold">{daemon.activeAccount ? name(daemon.activeAccount.id) : i18n.t("accounts.noneReported")}</p>
    </div>
    <div class="card p-3">
      <p class="eyebrow">{i18n.t("accounts.switchRule")}</p>
      <p class="mt-1 text-sm"><span class="font-semibold">{i18n.t("accounts.switchAt", { percent: i18n.percent(threshold / 100) })}</span> · {autoReturn ? i18n.t("accounts.returnAuto") : i18n.t("accounts.returnManual")}</p>
    </div>
    <div class="card p-3" data-testid="recovery-indicator">
      <p class="eyebrow">{i18n.t("accounts.return")}</p>
      {#if lastRecovery}
        <p class="mt-1 flex items-center gap-1.5 text-sm text-ok"><Icon name="swap" size={14} />{i18n.t("status.recovered", { to: name(lastRecovery.to) })} · {time(lastRecovery.at)}</p>
        <p class="text-2xs text-muted">{i18n.t("status.switchedBack")}</p>
      {:else}
        <p class="mt-1 text-sm text-muted">{i18n.t("accounts.noReturn")}</p>
      {/if}
    </div>
  </div>

  <!-- Accounts -->
  <section aria-label={i18n.t("accounts.title")}>
    <div class="mb-2 flex items-center justify-between">
      <h2 class="text-sm font-semibold">{i18n.t("accounts.subscriptions")}</h2>
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.showSettings("providers", "fallback")}><Icon name="settings" size={13} />{i18n.t("accounts.whenOut")}</button>
    </div>
    {#if accounts.length === 0}
      <div class="card p-6 text-center text-sm text-muted">
        {daemon.isLive ? i18n.t("limits.noAccounts") : i18n.t("accounts.none")}
      </div>
    {:else}
      <div class="grid gap-3 md:grid-cols-2">
        {#each accounts as a (a.id)}
          <article class="card flex flex-col gap-3 p-4 {a.status === 'active' ? 'ring-1 ring-ok/40' : ''}" data-testid="account-{a.id}" aria-label="{a.provider} {a.account}">
            <div class="flex items-start gap-3">
              <span class="flex size-9 items-center justify-center rounded-lg bg-raised text-sm font-bold">{a.provider.slice(0, 1)}</span>
              <div class="min-w-0 flex-1">
                <p class="truncate text-sm font-semibold">{a.provider} {a.account}</p>
                <p class="truncate text-xs text-muted">{a.plan || i18n.t("accounts.planUnknown")}</p>
              </div>
              <span class="chip {STATUS_CLASS[a.status]}">{i18n.t(`accounts.state.${a.status}`)}</span>
            </div>
            <div class="grid grid-cols-3 gap-3">
              <Meter label={i18n.t("accounts.meter.live")} pct={a.live.pct} detail={a.live.resetsAt ? i18n.t("accounts.resetsAt", { time: time(a.live.resetsAt) }) : ago(a.live.observedAt)} testId="meter-live-{a.id}" />
              <Meter label={i18n.t("accounts.meter.passive")} pct={a.passive.pct} detail={ago(a.passive.observedAt)} />
              <Meter label={i18n.t("accounts.meter.cap")} pct={capPct(a)} detail={a.planCap ? i18n.t("accounts.capDetail", { used: a.planCap.used, cap: a.planCap.cap, unit: a.planCap.unit }) : i18n.t("accounts.capUnknown")} />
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
    <section class="card p-4" aria-label={i18n.t("accounts.groups")}>
      <h2 class="mb-1 flex items-center gap-2 text-sm font-semibold"><Icon name="layers" size={15} class="text-faint" />{i18n.t("accounts.groups")}</h2>
      <p class="mb-3 text-xs text-muted">{i18n.t("accounts.groupsBody")}</p>
      {#each daemon.state.tiers as tier (tier.id)}
        <div class="mb-3 last:mb-0">
          <p class="mb-1.5 text-xs font-medium">{tier.label}</p>
          <div class="flex flex-wrap gap-1.5">
            {#each tier.models as m (m)}
              {@const served = accounts.filter((a) => a.models.includes(m))}
              <span class="chip {served.some((a) => a.status === 'active') ? 'border-ok/40 text-ok' : served.length ? '' : 'text-faint line-through'}" title={served.length ? i18n.t("accounts.servedBy", { accounts: i18n.list(served.map((a) => name(a.id))) }) : i18n.t("accounts.notServed")}>
                {modelLabel(m)}<span class="text-2xs text-muted">×{i18n.number(served.length)}</span>
              </span>
            {/each}
          </div>
        </div>
      {:else}
        <p class="text-xs text-muted">{i18n.t("accounts.groupsEmpty")}</p>
      {/each}
    </section>

    <!-- Failover trail -->
    <section class="card p-4" aria-label={i18n.t("accounts.switches")} data-testid="failover-trail">
      <h2 class="mb-3 flex items-center gap-2 text-sm font-semibold"><Icon name="swap" size={15} class="text-faint" />{i18n.t("accounts.switches")}</h2>
      {#if trail.length === 0}
        <p class="text-xs text-muted">{i18n.t("accounts.switchesEmpty")}</p>
      {:else}
        <ol class="relative ms-1.5 space-y-3 border-s border-line ps-4">
          {#each trail as f (f.id)}
            <li class="relative text-xs">
              <span class="absolute top-1 -start-[21px] size-2.5 rounded-full ring-2 ring-surface {f.reason === 'recovered' ? 'bg-ok' : f.reason === 'exhausted' ? 'bg-danger' : 'bg-warn'}"></span>
              <p class="font-medium"><bdi>{name(f.from)}</bdi> <Icon name="arrowRight" size={11} class="inline text-muted rtl:-scale-x-100" /> <bdi>{name(f.to)}</bdi></p>
              <p class="text-muted">{i18n.t(FAILOVER_REASON_LABEL[f.reason])}{#if f.task}{" · "}<bdi>{f.task}</bdi>{/if} · {time(f.at)}</p>
            </li>
          {/each}
        </ol>
      {/if}
    </section>
  </div>
</div>
