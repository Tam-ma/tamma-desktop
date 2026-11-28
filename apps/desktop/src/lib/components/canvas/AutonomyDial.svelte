<!--
  Autonomy Dial (70–100). A dial change is a daemon policy change: the shown
  value is the daemon's committed value; dragging only previews until commit.
-->
<script lang="ts">
  import { Popover, Slider } from "bits-ui";
  import { AUTONOMY_MAX, AUTONOMY_MIN } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";

  let draft = $state<number | null>(null);
  let error = $state<string | null>(null);
  const shown = $derived(draft ?? daemon.state.autonomy);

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
    class="flex items-center gap-1.5 rounded-md border border-border px-2 py-0.5 text-xs hover:bg-surface-2"
    aria-label="Autonomy dial {daemon.state.autonomy}"
  >
    <span class="text-muted">Dial</span>
    <span class="font-mono font-semibold tabular-nums">{daemon.state.autonomy}</span>
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content
      sideOffset={6}
      class="z-50 w-64 rounded-lg border border-border bg-surface p-3 text-xs shadow-xl"
    >
      <div class="mb-2 flex items-baseline justify-between">
        <span class="font-semibold">Autonomy Dial</span>
        <span class="font-mono text-lg tabular-nums">{shown}</span>
      </div>
      <Slider.Root
        type="single"
        min={AUTONOMY_MIN}
        max={AUTONOMY_MAX}
        step={1}
        value={shown}
        onValueChange={(v) => (draft = v)}
        onValueCommit={(v) => void commit(v)}
        class="relative flex h-5 w-full touch-none items-center select-none"
      >
        <span class="relative h-1 w-full grow rounded-full bg-raised">
          <Slider.Range class="absolute h-full rounded-full bg-accent" />
        </span>
        <Slider.Thumb index={0} aria-label="Autonomy" class="block size-4 rounded-full border-2 border-accent bg-bg" />
      </Slider.Root>
      <div class="mt-1 flex justify-between text-muted"><span>70 · ask more</span><span>100 · autonomous</span></div>
      <p class="mt-2 text-muted">Always-escalate actions (force-push, prod deploy) ask at every setting.</p>
      {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
