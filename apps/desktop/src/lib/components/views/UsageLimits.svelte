<!--
  Usage & Limits (⌘U). One surface for token usage / API-equivalent cost
  (Usage) and pooled subscription windows (Limits). U / L switch tabs and
  ⌘⇧1–4 pick the range when focus is not in a text field. Environment and
  range filter the Usage tab; Refresh always re-checks limits (automatic
  checks are throttled to one per five minutes).
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { isMacPlatform, resolveUsageShortcut } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatElapsed } from "../../usage/limits";
  import { environmentsOf, USAGE_RANGES } from "../../usage/model";
  import Icon from "../primitives/Icon.svelte";
  import AccountSwitcher from "../usage/AccountSwitcher.svelte";
  import LimitsTab from "../usage/LimitsTab.svelte";
  import UsageTab from "../usage/UsageTab.svelte";

  let now = $state(Date.now());
  $effect(() => {
    // Once on open: reading the store here must not re-run this (and reset the clock).
    untrack(() => {
      void usage.refresh();
      void usage.loadOutside();
    });
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => {
      clearInterval(t);
      // Closing the view stops asking for Antigravity history; opening it again carries on.
      usage.cancelOutside();
    };
  });
  const envs = $derived(environmentsOf([...daemon.state.usage, ...usage.outside]));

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
    await Promise.all([usage.checkAll({manual: true}), usage.loadOutside()]);
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div class="mx-auto flex max-w-6xl flex-col gap-4 p-5" data-testid="usage-limits">
  <div class="flex flex-wrap items-center gap-2">
    <div class="seg" role="tablist" aria-label="Usage and Limits">
      <button type="button" role="tab" id="usage-tab-btn" aria-selected={ui.usageTab === "usage"} aria-controls="usage-panel" onclick={() => (ui.usageTab = "usage")}>Usage <span class="kbd ml-1">U</span></button>
      <button type="button" role="tab" id="limits-tab-btn" aria-selected={ui.usageTab === "limits"} aria-controls="usage-panel" onclick={() => (ui.usageTab = "limits")}>Limits <span class="kbd ml-1">L</span></button>
    </div>
    {#if ui.usageTab === "usage"}
      <label class="ml-2 flex items-center gap-1.5 text-xs text-muted">
        <Icon name="server" size={13} />
        <select class="field !h-7 !w-auto !py-0 text-xs" bind:value={ui.usageEnv} aria-label="Environment">
          <option value="all">All environments</option>
          {#each envs as env (env)}
            <option value={env}>{env}</option>
          {/each}
        </select>
      </label>
      <div class="seg" role="radiogroup" aria-label="Range">
        {#each USAGE_RANGES as r, i (r)}
          <button type="button" role="radio" aria-checked={ui.usageRange === r} title="{r} (⌘⇧{i + 1})" onclick={() => ui.setUsageRange(r)}>{r}</button>
        {/each}
      </div>
    {/if}
    <span class="ml-auto text-2xs text-faint" data-testid="checked-at">
      {#if usage.loading}
        Checking…
      {:else if usage.checkedAt}
        {@const elapsed = formatElapsed(now - usage.checkedAt)}
        {elapsed ? i18n.t("usage.checkedAgo", { time: elapsed }) : i18n.t("usage.checkedJustNow")}
      {:else}
        Not checked yet
      {/if}
    </span>
    <button type="button" class="btn btn-sm" onclick={() => void refresh()} disabled={usage.loading} aria-label="Refresh usage and limits"><Icon name="refresh" size={13} />Refresh</button>
  </div>
  {#if usage.error}<p class="text-xs text-warn" role="alert">Limits check failed: {usage.error} — showing the last reading.</p>{/if}

  <div id="usage-panel" role="tabpanel" aria-labelledby={ui.usageTab === "usage" ? "usage-tab-btn" : "limits-tab-btn"}>
    {#if ui.usageTab === "usage"}
      <UsageTab {now} />
    {:else}
      <div class="mb-4"><AccountSwitcher /></div>
      <LimitsTab {now} />
    {/if}
  </div>
</div>
