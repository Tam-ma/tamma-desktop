<!--
  Autonomy Dial (70–100). A dial change is a daemon policy change: the shown
  value is the daemon's committed value; dragging only previews until commit.
  Ticks mark where always-escalate-adjacent classes become auto-allowed; the
  hard always-escalate floor (force-push, prod deploy) never moves.
-->
<script lang="ts">
  import { Popover, Slider } from "bits-ui";
  import { AUTONOMY_MAX, AUTONOMY_MIN } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  const TICKS = [
    { at: 75, label: "Reviews auto-accepted" },
    { at: 85, label: "Dependency bumps" },
    { at: 95, label: "Merges to main" },
  ] as const;

  let draft = $state<number | null>(null);
  let error = $state<string | null>(null);
  const shown = $derived(draft ?? daemon.state.autonomy);
  const effect = $derived(
    TICKS.filter((t) => shown >= t.at)
      .map((t) => t.label)
      .join(" · ") || "Every gate asks you",
  );
  const pos = (v: number) => ((v - AUTONOMY_MIN) / (AUTONOMY_MAX - AUTONOMY_MIN)) * 100;

  async function commit(value: number): Promise<void> {
    error = null;
    try {
      const receipt = await daemon.setAutonomy(value);
      if (receipt.state !== "committed") error = receipt.reason ?? "change was not committed";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      draft = null;
    }
  }
</script>

<Popover.Root>
  <Popover.Trigger
    class="flex h-8 items-center gap-2 rounded-lg border border-border px-2.5 text-xs transition-colors hover:bg-surface-2 data-[state=open]:border-border-strong data-[state=open]:bg-raised"
    aria-label="Autonomy dial {daemon.state.autonomy}"
  >
    <Icon name="sliders" size={14} class="text-muted" />
    <span class="hidden text-muted @[44rem]:inline">Dial</span>
    <span class="font-mono font-semibold tabular-nums">{daemon.state.autonomy}</span>
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content sideOffset={8} align="end" class="z-50 w-80 rounded-xl border border-border bg-surface p-4 text-xs shadow-[var(--shadow-pop)]">
      <div class="mb-3 flex items-baseline justify-between">
        <span class="text-sm font-semibold">Autonomy Dial</span>
        <span class="font-mono text-2xl font-semibold tabular-nums" aria-live="polite">{shown}</span>
      </div>
      <Slider.Root
        type="single"
        min={AUTONOMY_MIN}
        max={AUTONOMY_MAX}
        step={1}
        value={shown}
        onValueChange={(v) => (draft = v)}
        onValueCommit={(v) => void commit(v)}
        class="relative flex h-6 w-full touch-none items-center select-none"
      >
        <span class="relative h-1.5 w-full grow rounded-full bg-raised">
          <Slider.Range class="absolute h-full rounded-full bg-accent" />
        </span>
        {#each TICKS as t (t.at)}
          <span class="pointer-events-none absolute top-1/2 h-3 w-0.5 -translate-y-1/2 rounded bg-border-strong" style:left="{pos(t.at)}%" title={t.label}></span>
        {/each}
        <Slider.Thumb index={0} aria-label="Autonomy" class="block size-4.5 rounded-full border-2 border-accent bg-bg shadow" />
      </Slider.Root>
      <div class="mt-1.5 flex justify-between text-[11px] text-muted"><span>70 · ask more</span><span>100 · autonomous</span></div>
      <p class="mt-3 rounded-lg bg-surface-2 px-2.5 py-2"><span class="text-muted">At {shown}:</span> {effect}</p>
      <p class="mt-2 flex items-start gap-1.5 text-muted"><Icon name="lock" size={13} class="mt-px" />Always-escalate actions (force-push, prod deploy, secret reads) ask at every setting.</p>
      {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
