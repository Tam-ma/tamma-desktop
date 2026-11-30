<!--
  One sub-thread: live virtualized output plus a direct steer composer. Steers
  are mirrored into the main orc thread by the daemon without starting an orc
  turn (unless the message mentions @orc). Steers still cost tokens: the
  sub-agent acts on them and the mirrored text grows orc's context.
-->
<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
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
  <div class="flex h-8 shrink-0 items-center gap-2 px-4 text-xs text-muted">
    <span class="font-semibold text-fg">@{sub.agent}</span>
    <span class="min-w-0 truncate">{sub.title}</span>
    <span class="ml-auto shrink-0">{sub.status === "waiting" ? "waiting on you" : sub.status}</span>
  </div>
  <VirtualStream items={sub.lines} label="@{sub.agent} sub-thread output" class="flex-1 px-4 py-1" estimateSize={22}>
    {#snippet row(line)}
      <p class="py-0.5 text-xs leading-5 {whoTone[line.who]}">{line.who === "user" ? "you → " : ""}{line.text}</p>
    {/snippet}
  </VirtualStream>
  <form
    class="flex shrink-0 items-center gap-2 px-3 pt-1 pb-2.5"
    onsubmit={(e) => {
      e.preventDefault();
      void steer();
    }}
  >
    <input
      class="h-8 min-w-0 flex-1 rounded-full border border-border bg-surface px-3.5 text-xs transition-colors placeholder:text-faint hover:border-border-strong focus:border-steer focus:outline-none"
      placeholder="Message @{sub.agent} directly…"
      aria-label="Message @{sub.agent}"
      bind:value={text}
    />
    <button type="submit" aria-label="Send to @{sub.agent}" class="flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-steer/15 px-3.5 text-xs font-medium text-steer transition-colors hover:bg-steer/25 disabled:opacity-40" disabled={!text.trim()}><Icon name="send" size={13} />Send</button>
  </form>
  {#if error}<p class="px-3 pb-1 text-2xs text-danger" role="alert">{error}</p>{/if}
</div>
