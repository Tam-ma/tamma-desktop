<!--
  Usage & Limits (⌘U). One surface for token usage / API-equivalent cost
  (Usage) and pooled subscription windows (Limits). U / L switch tabs and
  ⌘⇧1–4 pick the range when focus is not in a text field. Environment and
  range filter the Usage tab; Refresh always re-checks limits (automatic
  checks are throttled to one per five minutes).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { isMacPlatform, resolveUsageShortcut } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatCountdown } from "../../usage/limits";
  import { environmentsOf, USAGE_RANGES } from "../../usage/model";
  import Icon from "../primitives/Icon.svelte";
  import AccountSwitcher from "../usage/AccountSwitcher.svelte";
  import LimitsTab from "../usage/LimitsTab.svelte";
  import UsageTab from "../usage/UsageTab.svelte";

  let now = $state(Date.now());
  $effect(() => {
    void usage.refresh();
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });
  const envs = $derived(environmentsOf(daemon.state.usage));

  function editable(t: EventTarget | null): boolean {
    return t instanceof HTMLElement && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
  }
  function onKeydown(e: KeyboardEvent): void {
    if (e.defaultPrevented || editable(e.target)) return;
    if (e.target instanceof Element && e.target.closest("[role=dialog]")) return;
    const hit = resolveUsageShortcut(e, typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent));
    if (!hit) return;
    e.preventDefault();
    if ("tab" in hit) ui.usageTab = hit.tab;
    else ui.setUsageRange(hit.range);
  }
  async function refresh(): Promise<void> {
    now = Date.now();
    await usage.refresh({ force: true });
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div class="mx-auto flex max-w-6xl flex-col gap-4 p-5" data-testid="usage-limits">
  <div class="flex flex-wrap items-center gap-2">
    <div class="seg" role="tablist" aria-label={i18n.t("usageLimits.title")}>
      <button type="button" role="tab" id="usage-tab-btn" aria-selected={ui.usageTab === "usage"} aria-controls="usage-panel" onclick={() => (ui.usageTab = "usage")}>{i18n.t("usageLimits.tab.usage")} <kbd class="kbd ms-1">U</kbd></button>
      <button type="button" role="tab" id="limits-tab-btn" aria-selected={ui.usageTab === "limits"} aria-controls="usage-panel" onclick={() => (ui.usageTab = "limits")}>{i18n.t("usageLimits.tab.limits")} <kbd class="kbd ms-1">L</kbd></button>
    </div>
    {#if ui.usageTab === "usage"}
      <label class="ms-2 flex items-center gap-1.5 text-xs text-muted">
        <Icon name="server" size={13} />
        <select class="field !h-7 !w-auto !py-0 text-xs" bind:value={ui.usageEnv} aria-label={i18n.t("limits.account.environment")}>
          <option value="all">{i18n.t("usageLimits.allEnvironments")}</option>
          {#each envs as env (env)}
            <option value={env}>{env}</option>
          {/each}
        </select>
      </label>
      <div class="seg" role="radiogroup" aria-label={i18n.t("usageLimits.range")}>
        {#each USAGE_RANGES as r, i (r)}
          <button type="button" role="radio" aria-checked={ui.usageRange === r} title={i18n.t("usageLimits.rangeTitle", { range: i18n.t(`usageLimits.range.${r}`), shortcut: i18n.ltr(`⌘⇧${i + 1}`) })} onclick={() => ui.setUsageRange(r)}>{i18n.t(`usageLimits.range.${r}`)}</button>
        {/each}
      </div>
    {/if}
    <span class="ms-auto text-2xs text-faint" data-testid="checked-at">
      {usage.loading ? i18n.t("common.checking") : usage.checkedAt ? i18n.t("time.checkedAgo", { duration: formatCountdown(now - usage.checkedAt) }) : i18n.t("usageLimits.notChecked")}
    </span>
    <button type="button" class="btn btn-sm" onclick={() => void refresh()} disabled={usage.loading} aria-label={i18n.t("usageLimits.refresh")}><Icon name="refresh" size={13} />{i18n.t("common.refresh")}</button>
  </div>
  {#if usage.error}<p class="text-xs text-warn" role="alert">{i18n.t("usageLimits.failed", { reason: usage.error })}</p>{/if}

  <div id="usage-panel" role="tabpanel" aria-labelledby={ui.usageTab === "usage" ? "usage-tab-btn" : "limits-tab-btn"}>
    {#if ui.usageTab === "usage"}
      <UsageTab {now} />
    {:else}
      <div class="mb-4"><AccountSwitcher /></div>
      <LimitsTab {now} />
    {/if}
  </div>
</div>
