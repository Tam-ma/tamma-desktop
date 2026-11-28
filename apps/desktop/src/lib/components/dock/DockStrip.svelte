<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const running = $derived(daemon.activeSubThreads.filter((s) => s.status === "running").length);
  const waiting = $derived(daemon.activeSubThreads.filter((s) => s.status === "waiting").length);
  const errored = $derived(daemon.activeSubThreads.filter((s) => s.status === "error").length);
</script>

<button
  type="button"
  class="flex h-7 w-full shrink-0 items-center gap-2 border-t border-border bg-surface px-3 text-left text-[11px] text-muted hover:text-fg"
  onclick={() => ui.setDockMode("open")}
  aria-label="Expand sub-thread dock"
  data-testid="dock-strip"
>
  <span class="font-semibold">Sub-threads</span>
  <span>· {running} running</span>
  <span>· {waiting} waiting</span>
  {#if errored}<span class="text-danger">· {errored} error</span>{/if}
  <span class="ml-auto">⌘J ⌃</span>
</button>
