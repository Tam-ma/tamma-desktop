<!--
  Provider Account Switcher & quota failover (D6-4), part of Usage & Limits.
  The picker lists every configured account with state icon + live session
  quota ("unknown" when unprobed, never a fake zero); "Auto — chain follows
  role" is the default and visually distinct from a pinned pick. "Switch now"
  asks tammad to plan a `ContextHandoff` (`provider.handoff.plan`) and opens
  the redacted handoff drawer — the raw native session id never renders.
  The failover timeline labels manual, automatic and recovered
  (`PROVIDER.QUOTA.RECOVERED` auto switch-back) switches differently.
-->
<script lang="ts">
  import { providerLabel } from "../../usage/model";
  import { Dialog, DropdownMenu } from "bits-ui";
  import { announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { AccountStatus, ProviderAccount } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatAccountDisplayName } from "../../stores/projection";
  import { ui } from "../../stores/ui.svelte";
  import { isDifferentCompanySwitch, normalizeHandoff, switchKind, timeline, type HandoffSummary } from "../../usage/handoff";
  import Icon, { type IconName } from "../primitives/Icon.svelte";

  let pinned = $state<string | null>(null);
  let handoff = $state<HandoffSummary | null>(null);
  let drawerOpen = $state(false);
  let error = $state<string | null>(null);
  let busy = $state(false);

  const accounts = $derived(daemon.state.accounts);
  const active = $derived(daemon.activeAccount);
  const trail = $derived(timeline(daemon.state.failover).slice(0, 8));
  const label = (a: ProviderAccount) => formatAccountDisplayName(providerLabel(a.provider), a.account) || a.id;
  const nameOf = (id: string) => {
    const a = accounts.find((x) => x.id === id);
    return a ? label(a) : id;
  };
  const STATE_ICON: Record<AccountStatus, IconName> = { active: "checkCircle", standby: "circleDashed", exhausted: "x", cooldown: "clock" };
  const pct = (a: ProviderAccount) => (a.live.pct === null ? i18n.t("switcher.unknown") : `${Math.round(a.live.pct)}%`);

  async function switchTo(a: ProviderAccount): Promise<void> {
    const workflow = daemon.state.activeProjectId;
    error = null;
    if (!workflow) {
      error = i18n.t("switcher.noWorkflow");
      return;
    }
    busy = true;
    try {
      handoff = normalizeHandoff(await daemon.request("daemon_call", { op: { op: "handoff_plan", workflow_id: workflow, target_instance_id: a.id } }));
      pinned = a.id;
      ui.rememberFocus();
      drawerOpen = true;
      announcer.announce("provider_switch", { from: active ? label(active) : "—", to: label(a), reason: "manual" });
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="rounded-xl border border-line bg-surface-2 p-3.5" aria-labelledby="switcher-title" data-testid="account-switcher">
  <div class="flex flex-wrap items-center gap-2">
    <h3 id="switcher-title" class="flex items-center gap-1.5 text-[13px] font-semibold"><Icon name="swap" size={14} class="text-faint" />{i18n.t("switcher.title")}</h3>
    <DropdownMenu.Root>
      <DropdownMenu.Trigger class="btn btn-sm ms-auto" data-testid="switcher-trigger" aria-label={i18n.t("switcher.trigger", { current: pinned ? nameOf(pinned) : i18n.t("switcher.auto") })}>
        <Icon name={pinned ? "target" : "route"} size={13} />{pinned ? nameOf(pinned) : i18n.t("switcher.auto")}<Icon name="chevronDown" size={12} />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content preventScroll={false} class="z-50 min-w-72 pop-surface p-1 text-xs" align="end" data-testid="switcher-menu">
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => (pinned = null)}>
            <Icon name="route" size={13} /><span class="flex-1">{i18n.t("switcher.auto")}</span>{#if !pinned}<Icon name="check" size={12} />{/if}
          </DropdownMenu.Item>
          <DropdownMenu.Separator class="my-1 h-px bg-line" />
          {#each accounts as a (a.id)}
            <DropdownMenu.Item
              class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active"
              aria-label={i18n.t("switcher.item", { name: label(a), state: i18n.t(`switcher.state.${a.status}`), pct: pct(a) })}
              onSelect={() => void switchTo(a)}
              data-testid="switch-{a.id}"
            >
              <Icon name={STATE_ICON[a.status]} size={13} class={a.status === "active" ? "text-ok" : a.status === "exhausted" ? "text-danger" : "text-muted"} />
              <span class="flex-1">{label(a)}</span>
              <span class="font-mono text-2xs {a.live.pct === null ? 'text-faint italic' : 'text-muted'}">{pct(a)}</span>
            </DropdownMenu.Item>
          {/each}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  </div>
  <p class="mt-1 text-2xs text-muted">{pinned ? i18n.t("switcher.pinnedNote") : i18n.t("switcher.autoNote")}{#if active} · {i18n.t("switcher.current", { name: label(active) })}{/if}</p>
  {#if busy}<p class="mt-1 text-2xs text-muted" role="status">{i18n.t("switcher.planning")}</p>{/if}
  {#if error}<p class="mt-1 text-2xs text-warn" role="alert">{error}</p>{/if}

  <h4 class="eyebrow mt-3 mb-1">{i18n.t("switcher.timeline")}</h4>
  <ol class="flex flex-col gap-1" data-testid="failover-timeline">
    {#each trail as f (f.id)}
      {@const rawKind = switchKind(f.reason)}
      {@const kind = rawKind === "recovered" && !isDifferentCompanySwitch(f.from, f.to, accounts) ? "automatic" : rawKind}
      <li class="flex items-center gap-2 text-xs" data-kind={kind}>
        <span class="w-11 font-mono text-2xs text-faint">{i18n.time(f.at)}</span>
        <span class="chip !h-5 text-2xs {kind === 'recovered' ? 'text-ok' : kind === 'manual' ? 'text-accent-2' : 'text-warn'}">{i18n.t(`switcher.kind.${kind}`)}</span>
        <span class="min-w-0 flex-1 truncate">{f.reason === "exhausted" ? i18n.t("switcher.limitReached", { from: nameOf(f.from), to: nameOf(f.to) }) : `${nameOf(f.from)} → ${nameOf(f.to)}`}</span>
        <span class="truncate text-muted">{f.task}</span>
      </li>
    {:else}
      <li class="text-2xs text-faint">{i18n.t("switcher.timelineEmpty")}</li>
    {/each}
  </ol>
</section>

<Dialog.Root bind:open={drawerOpen}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content onCloseAutoFocus={(e) => { if (ui.restoreFocus()) e.preventDefault(); }} class="fixed inset-y-0 end-0 z-50 flex w-[420px] max-w-[92vw] flex-col border-s border-line bg-surface shadow-pop" data-testid="handoff-drawer">
      <div class="flex items-center gap-2 border-b border-line px-4 py-3">
        <Icon name="swap" size={16} class="text-faint" />
        <Dialog.Title class="flex-1 text-sm font-semibold">{i18n.t("handoff.title")}</Dialog.Title>
        <Dialog.Close class="icon-btn" aria-label={i18n.t("common.close")}><Icon name="x" size={15} /></Dialog.Close>
      </div>
      {#if handoff}
        <div class="min-h-0 flex-1 overflow-y-auto p-4 text-xs">
          <Dialog.Description class="text-muted">{i18n.t("handoff.description", { target: nameOf(handoff.target) })}</Dialog.Description>
          <dl class="mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 font-mono text-2xs">
            <dt class="font-sans text-muted">{i18n.t("handoff.id")}</dt><dd>{handoff.id}</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.status")}</dt><dd>{handoff.status} · {i18n.t("switcher.kind.manual")}</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.strategy")}</dt><dd>{handoff.strategy}</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.runs")}</dt><dd>{handoff.coveredRuns.join(", ") || "—"} (≤ {handoff.throughOrdinal})</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.checkpoint")}</dt><dd>{handoff.checkpointId ?? "—"}</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.thread")}</dt><dd data-testid="handoff-thread">{handoff.nativeThreadRetained ? i18n.t("handoff.threadRetained") : i18n.t("handoff.threadFresh")}</dd>
            <dt class="font-sans text-muted">{i18n.t("handoff.generator")}</dt><dd>{handoff.generator}</dd>
          </dl>
          <h3 class="eyebrow mt-4 mb-1">{i18n.t("handoff.summary")}</h3>
          <pre class="rounded-lg bg-bg p-3 font-mono text-2xs whitespace-pre-wrap select-text" data-testid="handoff-summary">{handoff.summary}</pre>
        </div>
      {/if}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
