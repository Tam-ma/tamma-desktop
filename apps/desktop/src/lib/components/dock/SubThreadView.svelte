<script lang="ts">
  import Approvals from "../canvas/Approvals.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import type { SubThread } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";

  let { sub }: { sub: SubThread } = $props();
  let text = $state("");
  let status = $state("");
  let sending = $state(false);
  let error = $state<string | null>(null);

  async function steer(): Promise<void> {
    const t = text.trim();
    if (!t || sending) return;
    status = "";
    sending = true;
    error = null;
    try {
      status = await daemon.steerSubThread(sub, t);
      if (text.trim() === t) text = "";
    } catch (e) {
      error = e instanceof Error && e.message === i18n.t("chat.inactive") ? e.message : i18n.t("chat.uncertain");
    } finally {
      sending = false;
    }
  }

  const whoTone = { agent: "text-fg", user: "text-steer", tool: "text-muted font-mono" } as const;
</script>

<div class="flex h-full min-h-0 flex-col" data-testid="subthread-view" data-subthread={sub.id}>
  <div class="flex h-8 items-center gap-2 border-b border-border px-3 text-[11px] text-muted">
    <span class="font-semibold text-fg">@{sub.agent}</span>
    <span class="min-w-0 truncate">{sub.title}</span>
    <span class="ml-auto shrink-0">{sub.status === "waiting" ? "waiting on you" : sub.status}</span>
  </div>
  <VirtualStream items={sub.lines} label="@{sub.agent} sub-thread output" class="flex-1 px-3 py-1" estimateSize={22}>
    {#snippet row(line)}
      <p class="py-0.5 text-xs {whoTone[line.who]}">{line.who === "user" ? "you → " : ""}{line.text}</p>
    {/snippet}
  </VirtualStream>
  <Approvals projectId={sub.projectId} subThreadId={sub.id} />
  <form
    class="steer-stripes flex items-center gap-1.5 border-t border-steer/30 p-2"
    onsubmit={(e) => {
      e.preventDefault();
      void steer();
    }}
  >
    <input
      class="h-8 min-w-0 flex-1 rounded-lg border border-border bg-bg px-2.5 text-xs placeholder:text-faint focus:border-steer focus:outline-none"
      placeholder={i18n.t("chat.direct", { agent: sub.agent })}
      aria-label={i18n.t("chat.direct", { agent: sub.agent })}
      bind:value={text}
    />
    <button type="submit" aria-label={i18n.t("chat.direct", { agent: sub.agent })} class="flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-steer/15 px-3 text-xs font-medium text-steer hover:bg-steer/25 disabled:opacity-40" disabled={!text.trim() || sending}><Icon name="send" size={13} />{i18n.t("chat.send")}</button>
  </form>
  {#if status}<p class="px-3 text-xs text-muted" role="status">{status}</p>{/if}
  {#if error}<p class="px-3 pb-1 text-[11px] text-danger" role="alert">{error}</p>{/if}
</div>
