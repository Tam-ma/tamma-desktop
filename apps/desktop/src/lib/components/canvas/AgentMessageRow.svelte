<!--
  Sending-side compact timeline row for agent-to-agent messages and waits
  (AGENT-THREAD-MESSAGING.md §3.3 / §4.5):
  - `Sent to <thread title> · queued|steered` linking to the target thread.
  - `Waiting on <thread title>…` while a wait runs (and resolved status once finished).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { AgentMessageSentItem, AgentWaitItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { openThread } from "../../threads/navigate";
  import Icon from "../primitives/Icon.svelte";

  let {
    item,
    targetTitle = undefined,
    onOpenThread = openThread,
  }: {
    item: AgentMessageSentItem | AgentWaitItem;
    targetTitle?: string;
    onOpenThread?: (threadId: string) => void;
  } = $props();

  const targetThreadId = $derived(item.kind === "agent_sent" ? item.toThreadId : item.targetThreadId);
  const explicitTitle = $derived(item.kind === "agent_sent" ? item.toThreadTitle : item.targetThreadTitle);
  const resolvedTitle = $derived(targetTitle?.trim() || daemon.threadTitle(targetThreadId, explicitTitle));
  /** Wire value kept for `data-outcome`; `outcomeText` is what people read. */
  const outcomeLabel = $derived.by(() => {
    if (item.kind !== "agent_sent") return "";
    if (item.outcome === "steered" || item.outcome === "steer") return "steered";
    if (item.outcome === "queued" || item.outcome === "queue") return "queued";
    return item.outcome || (item.mode === "steer" ? "steered" : "queued");
  });
  const outcomeText = $derived(outcomeLabel === "steered" ? i18n.t("agentMessage.delivered") : outcomeLabel === "queued" ? i18n.t("agentMessage.queued") : outcomeLabel);
  const time = (at: number) => i18n.time(at);
</script>

{#if item.kind === "agent_sent"}
  <div
    class="flex items-center gap-2 rounded-control border border-agent-msg-border/50 bg-agent-msg-surface/60 px-3 py-1.5 text-xs"
    data-testid="agent-message-row"
    data-kind="agent_sent"
    data-outcome={outcomeLabel}
  >
    <Icon name="send" size={12} class="text-agent-msg" />
    <span class="min-w-0 flex-1 truncate text-muted">
      {i18n.t("agentMessage.sentTo")}
      <button
        type="button"
        class="font-medium text-agent-msg underline-offset-2 hover:underline"
        data-testid="agent-target-link"
        title={i18n.t("agentMessage.open", { title: resolvedTitle })}
        onclick={() => onOpenThread(targetThreadId)}
      >{resolvedTitle}</button>
      <span aria-hidden="true"> · </span>
      <span class="font-medium text-fg" data-testid="agent-outcome">{outcomeText}</span>
    </span>
    <span class="shrink-0 text-2xs text-faint tabular-nums">{time(item.at)}</span>
  </div>
{:else}
  <div
    class="flex items-center gap-2 rounded-control border border-agent-msg-border/50 bg-agent-msg-surface/60 px-3 py-1.5 text-xs"
    data-testid="agent-message-row"
    data-kind="agent_wait"
    data-status={item.status}
  >
    {#if item.status === "waiting"}
      <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-agent-msg" aria-hidden="true"></span>
      <Icon name="clock" size={12} class="text-agent-msg" />
      <span class="min-w-0 flex-1 truncate text-muted">
        {i18n.t("agentMessage.waitingOn")}
        <button
          type="button"
          class="font-medium text-agent-msg underline-offset-2 hover:underline"
          data-testid="agent-target-link"
          title={i18n.t("agentMessage.open", { title: resolvedTitle })}
          onclick={() => onOpenThread(targetThreadId)}
        >{resolvedTitle}</button>…
      </span>
    {:else if item.status === "timed_out"}
      <Icon name="clock" size={12} class="text-warn" />
      <span class="min-w-0 flex-1 truncate text-muted">
        {i18n.t("agentMessage.waitedOn")}
        <button
          type="button"
          class="font-medium text-agent-msg underline-offset-2 hover:underline"
          data-testid="agent-target-link"
          title={i18n.t("agentMessage.open", { title: resolvedTitle })}
          onclick={() => onOpenThread(targetThreadId)}
        >{resolvedTitle}</button>
        <span aria-hidden="true"> · </span>
        <span class="font-medium text-warn" data-testid="agent-wait-outcome">{i18n.t("agentMessage.timedOut")}</span>
      </span>
    {:else}
      <Icon name="checkCircle" size={12} class="text-ok" />
      <span class="min-w-0 flex-1 truncate text-muted">
        {i18n.t("agentMessage.waitedOn")}
        <button
          type="button"
          class="font-medium text-agent-msg underline-offset-2 hover:underline"
          data-testid="agent-target-link"
          title={i18n.t("agentMessage.open", { title: resolvedTitle })}
          onclick={() => onOpenThread(targetThreadId)}
        >{resolvedTitle}</button>
        <span aria-hidden="true"> · </span>
        <span class="font-medium text-ok" data-testid="agent-wait-outcome">{i18n.t("agentMessage.done")}</span>
      </span>
    {/if}
    <span class="shrink-0 text-2xs text-faint tabular-nums">{time(item.finishedAt ?? item.at)}</span>
  </div>
{/if}
