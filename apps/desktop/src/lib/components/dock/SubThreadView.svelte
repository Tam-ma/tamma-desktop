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
  <div class="flex h-8 shrink-0 items-center gap-2 px-4 text-xs text-muted">
    <bdi class="font-semibold text-fg">@{sub.agent}</bdi>
    <span class="min-w-0 truncate" dir="auto">{sub.title}</span>
    <span class="ms-auto shrink-0">{i18n.t(`agents.status.${sub.status}`)}</span>
  </div>
  <VirtualStream items={sub.lines} label={i18n.t("dock.output", { agent: sub.agent })} class="flex-1 px-4 py-1" estimateSize={22}>
    {#snippet row(line)}
      <p class="py-0.5 text-xs leading-5 {whoTone[line.who]}" dir="auto">{#if line.who === "user"}{i18n.t("steer.you")}{" "}{/if}{line.text}</p>
    {/snippet}
  </VirtualStream>
  <Approvals projectId={sub.projectId} subThreadId={sub.id} />
  <form
    class="flex shrink-0 items-center gap-2 px-3 pt-1 pb-2.5"
    onsubmit={(e) => {
      e.preventDefault();
      void steer();
    }}
  >
    <input
      class="h-8 min-w-0 flex-1 rounded-full border border-border bg-surface px-3.5 text-xs transition-colors placeholder:text-faint hover:border-border-strong focus:border-steer focus:outline-none"
      placeholder={i18n.t("chat.direct", { agent: sub.agent })}
      aria-label={i18n.t("chat.direct", { agent: sub.agent })}
      bind:value={text}
    />
    <button type="submit" aria-label={i18n.t("chat.direct", { agent: sub.agent })} class="flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-steer/15 px-3.5 text-xs font-medium text-steer transition-colors hover:bg-steer/25 disabled:opacity-40" disabled={!text.trim() || sending}><Icon name="send" size={13} />{i18n.t("chat.send")}</button>
  </form>
  {#if status}<p class="px-4 pb-1 text-xs text-muted" role="status">{status}</p>{/if}
  {#if error}<p class="px-4 pb-1 text-2xs text-danger" role="alert">{error}</p>{/if}
</div>
