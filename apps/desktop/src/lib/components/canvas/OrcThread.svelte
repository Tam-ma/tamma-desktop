<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
</script>

<div class="flex h-full min-h-0 flex-col">
  {#if daemon.activeThread.length === 0}
    <div class="flex flex-1 flex-col items-center justify-center gap-1.5 px-6 text-center" data-testid="thread-empty">
      {#if daemon.connection.phase === "connecting"}
        <p class="text-sm text-muted">Connecting…</p>
      {:else}
        <h2 class="text-base font-semibold">What should we work on?</h2>
        <p class="max-w-sm text-[13px] text-muted">Describe the task below. Tamma plans the work, runs it through your agents and asks you when a decision is needed.</p>
      {/if}
    </div>
  {:else}
    <VirtualStream items={daemon.activeThread} label="Conversation" class="flex-1 pt-2 pb-4" testId="orc-stream"
      estimateSize={52}
      scrollToId={ui.jumpTarget}
      onScrolled={() => (ui.jumpTarget = null)}
    >
      {#snippet row(item)}
        <OrcRow {item} />
      {/snippet}
    </VirtualStream>
  {/if}
  <Composer />
</div>
