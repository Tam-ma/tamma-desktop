<!--
  Top-bar provider chip: the active account's session meter. Clicking opens a
  popover with the pooled Limits snapshot and a link into Usage & Limits (⌘U).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { Popover } from "bits-ui";
  import { FAILOVER_REASON_LABEL } from "../../config/studio";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import LimitsSnapshot from "../usage/LimitsSnapshot.svelte";

  const q = $derived(daemon.state.quota);
  const pct = $derived(q.sessionPct);
  const tone = $derived(
    q.level === "critical" ? "bg-danger" : q.level === "warn" ? "bg-warn" : q.level === "unknown" ? "bg-dim" : "bg-fg",
  );
  const lastFailover = $derived(daemon.state.failover.at(-1) ?? null);
  let open = $state(false);

  function openFull(): void {
    open = false;
    ui.openUsage("limits");
  }
</script>

<Popover.Root bind:open>
  <Popover.Trigger
    class="flex h-7 items-center gap-2 rounded-control px-2 text-xs transition-colors hover:bg-hover data-[state=open]:bg-active {ui.view === 'providers' ? 'bg-active' : ''}"
    aria-label={pct === null ? i18n.t("quota.pill.unknown", { account: `${q.provider} ${q.account}` }) : i18n.t("quota.pill", { account: `${q.provider} ${q.account}`, percent: i18n.percent(pct / 100) })}
    title={i18n.t("usageLimits.title")}
    data-testid="quota-pill"
  >
    <Icon name="usage" size={14} class={q.level === "critical" ? "text-danger" : q.level === "warn" ? "text-warn" : "text-faint"} />
    <span class="relative h-1 w-12 overflow-hidden rounded-full bg-meter" aria-hidden="true">
      {#if pct === null}
        <span class="hatch absolute inset-0"></span>
      {:else}
        <span class="absolute inset-y-0 start-0 rounded-full {tone}" style:width="{pct}%"></span>
      {/if}
    </span>
    <span class="w-8 text-end font-mono text-2xs text-muted tabular-nums">{pct === null ? "—" : i18n.percent(pct / 100)}</span>
    {#if lastFailover}
      <span class="flex items-center text-muted" title={i18n.t("quota.lastSwitch", { from: lastFailover.from, to: lastFailover.to, reason: i18n.t(FAILOVER_REASON_LABEL[lastFailover.reason]) })}><Icon name="swap" size={13} /></span>
    {/if}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content sideOffset={8} align="end" class="pop-surface z-50 flex max-h-[70vh] w-[380px] flex-col p-3 text-xs" data-testid="limits-popover">
      <div class="mb-2 flex items-center gap-2">
        <span class="text-[13px] font-semibold">{i18n.t("usageLimits.tab.limits")}</span>
        <span class="text-2xs text-faint">{i18n.t("quota.allAccounts")}</span>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto pe-0.5"><LimitsSnapshot /></div>
      <button type="button" class="btn btn-sm mt-2.5 justify-center" onclick={openFull}>{i18n.t("quota.openFull")} <span class="kbd">{SHORTCUT_LABELS.openUsage}</span></button>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
