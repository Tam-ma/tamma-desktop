<!--
  One sub-thread: live virtualized output plus a direct steer composer. Steers
  are silently mirrored into the main orc thread by the daemon (0 orc tokens
  unless the message mentions @orc).
-->
<script lang="ts">
  import type { SubThread } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";

  let { sub }: { sub: SubThread } = $props();
  let text = $state("");
  let error = $state<string | null>(null);

  async function steer(): Promise<void> {
    const t = text.trim();
    if (!t) return;
    error = null;
    try {
      const receipt = await daemon.steerSubThread(sub.id, t);
      if (receipt.state === "committed") text = "";
      else error = receipt.reason ?? `not delivered (${receipt.state})`;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  const whoTone = { agent: "text-fg", user: "text-steer", tool: "text-muted font-mono" } as const;
</script>

<div class="flex h-full min-h-0 flex-col" data-testid="subthread-view" data-subthread={sub.id}>
  <div class="flex items-center gap-2 border-b border-border px-3 py-1 text-[11px] text-muted">
    <span class="font-semibold text-fg">@{sub.agent}</span>
    <span class="truncate">{sub.title}</span>
    <span class="ml-auto">{sub.status}</span>
  </div>
  <VirtualStream items={sub.lines} label="@{sub.agent} sub-thread output" class="flex-1 px-3 py-1" estimateSize={22}>
    {#snippet row(line)}
      <p class="py-0.5 text-xs {whoTone[line.who]}">{line.who === "user" ? "you → " : ""}{line.text}</p>
    {/snippet}
  </VirtualStream>
  <form
    class="flex gap-2 border-t border-border p-1.5"
    onsubmit={(e) => {
      e.preventDefault();
      void steer();
    }}
  >
    <input
      class="min-w-0 flex-1 rounded border border-border bg-bg px-2 py-1 text-xs placeholder:text-muted focus:border-steer focus:outline-none"
      placeholder="Steer @{sub.agent} directly (silently mirrored to orc)…"
      aria-label="Steer @{sub.agent}"
      bind:value={text}
    />
    <button type="submit" class="rounded bg-steer/20 px-2 text-xs text-steer disabled:opacity-40" disabled={!text.trim()}>Steer</button>
  </form>
  {#if error}<p class="px-3 pb-1 text-[11px] text-danger" role="alert">{error}</p>{/if}
</div>
