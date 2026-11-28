<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { SHORTCUT_LABELS } from "../../keybindings";

  const running = $derived(daemon.activeSubThreads.filter((s) => s.status === "running").length);
  const waiting = $derived(daemon.activeSubThreads.filter((s) => s.status === "waiting").length);
  const errored = $derived(daemon.activeSubThreads.filter((s) => s.status === "error").length);
</script>

<button
  type="button"
  class="flex h-8 w-full shrink-0 items-center gap-2.5 border-t border-border bg-surface px-3 text-left text-[11px] text-muted transition-colors hover:bg-surface-2 hover:text-fg"
  onclick={() => ui.setDockMode("open")}
  aria-label="Expand sub-thread dock"
  data-testid="dock-strip"
>
  <Icon name="terminal" size={14} />
  <span class="font-semibold text-fg">Sub-threads</span>
  <span class="flex items-center gap-1"><span class="size-1.5 rounded-full bg-ok"></span>{running} running</span>
  <span class="flex items-center gap-1"><span class="size-1.5 rounded-full bg-warn"></span>{waiting} waiting</span>
  {#if errored}<span class="flex items-center gap-1 text-danger"><span class="size-1.5 rounded-full bg-danger"></span>{errored} error</span>{/if}
  <span class="ml-auto flex items-center gap-1.5"><span class="kbd">{SHORTCUT_LABELS.toggleDock}</span><Icon name="chevronUp" size={14} /></span>
</button>
