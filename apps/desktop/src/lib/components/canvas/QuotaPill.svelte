<!--
  Top-bar provider chip: the active account's session meter. Clicking opens a
  popover with the pooled Limits snapshot and a link into Usage & Limits (⌘U).
-->
<script lang="ts">
  import { Popover } from "bits-ui";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import LimitsSnapshot from "../usage/LimitsSnapshot.svelte";

  const q = $derived(daemon.state.quota);
  const pct = $derived(q.sessionPct);
  const tone = $derived(
    q.level === "critical" ? "bg-danger" : q.level === "warn" ? "bg-warn" : q.level === "unknown" ? "bg-dim" : "bg-accent",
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
    class="flex h-8 items-center gap-2 rounded-lg border px-2.5 text-xs transition-colors hover:bg-hover data-[state=open]:border-border-strong data-[state=open]:bg-raised {ui.view === 'providers' ? 'border-border-strong bg-raised' : 'border-border'}"
    aria-label="Provider limits: {q.provider} {q.account}, session {pct === null ? 'unknown' : `${pct}% used`}"
    title="Usage & Limits"
    data-testid="quota-pill"
  >
    <Icon name="usage" size={14} class={q.level === "critical" ? "text-danger" : q.level === "warn" ? "text-warn" : "text-accent"} />
    <span class="hidden max-w-28 truncate font-medium @[46rem]:inline">{q.provider} {q.account}</span>
    <span class="relative h-1.5 w-14 overflow-hidden rounded-full bg-meter" aria-hidden="true">
      {#if pct === null}
        <span class="hatch absolute inset-0"></span>
      {:else}
        <span class="absolute inset-y-0 left-0 rounded-full {tone}" style:width="{pct}%"></span>
      {/if}
    </span>
    <span class="w-8 text-right font-mono text-[11px] text-muted tabular-nums">{pct === null ? "—" : `${pct}%`}</span>
    {#if lastFailover}
      <span class="flex items-center text-muted" title="Last failover: {lastFailover.from} → {lastFailover.to} ({lastFailover.reason})"><Icon name="swap" size={13} /></span>
    {/if}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content sideOffset={8} align="end" class="z-50 flex max-h-[70vh] w-[380px] flex-col rounded-xl border border-border bg-pop p-3 text-xs shadow-[var(--shadow-pop)]" data-testid="limits-popover">
      <div class="mb-2 flex items-center gap-2">
        <span class="text-[13px] font-semibold">Limits</span>
        <span class="text-[11px] text-faint">pooled across accounts</span>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto pr-0.5"><LimitsSnapshot /></div>
      <button type="button" class="btn btn-sm mt-2.5 justify-center" onclick={openFull}>Open Usage & Limits <span class="kbd">{SHORTCUT_LABELS.openUsage}</span></button>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
