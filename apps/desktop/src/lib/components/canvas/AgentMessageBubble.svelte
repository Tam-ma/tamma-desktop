<!--
  Receiving-side bubble for a message sent by another agent thread
  (AGENT-THREAD-MESSAGING.md §3.3 / §4.5). Uses the dedicated
  agent-message tokens so it is visually distinct from user rows and never
  styled like a user bubble, with a clickable `From agent · <thread title>`
  chip linking to the sender thread.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageItem, ThreadMessage } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { openThread } from "../../threads/navigate";
  import Icon from "../primitives/Icon.svelte";

  let {
    message,
    senderTitle = undefined,
    onOpenThread = openThread,
  }: {
    message: MessageItem | ThreadMessage;
    senderTitle?: string;
    onOpenThread?: (threadId: string) => void;
  } = $props();

  const senderThreadId = $derived(message.senderThreadId ?? null);
  const resolvedTitle = $derived(
    senderTitle?.trim() || daemon.threadTitle(senderThreadId, message.senderThreadTitle),
  );
  const hop = $derived(message.hop ?? 0);
  const streaming = $derived("streaming" in message ? message.streaming : false);
  const time = (at: number) => i18n.time(at);
</script>

<article
  class="rounded-card border border-agent-msg-border/60 border-s-2 border-s-agent-msg bg-agent-msg-surface px-4 py-3"
  aria-label={i18n.t("agentMessage.from", { title: resolvedTitle })}
  data-testid="agent-message-bubble"
  data-sender-kind="agent"
  data-sender-thread-id={senderThreadId ?? undefined}
  data-hop={hop > 0 ? hop : undefined}
>
  <header class="flex flex-wrap items-center gap-2 text-xs">
    {#if senderThreadId}
      <button
        type="button"
        class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-agent-msg-border bg-bg/60 px-2.5 py-0.5 text-xs font-medium text-agent-msg transition-colors hover:bg-hover"
        title={i18n.t("agentMessage.open", { title: resolvedTitle })}
        data-testid="agent-sender-chip"
        onclick={() => onOpenThread(senderThreadId)}
      >
        <Icon name="threads" size={12} stroke={2} />
        <span class="truncate">{i18n.t("agentMessage.chip", { title: resolvedTitle })}</span>
        <Icon name="arrowRight" size={11} stroke={2} class="rtl:-scale-x-100" />
      </button>
    {:else}
      <span
        class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-agent-msg-border bg-bg/60 px-2.5 py-0.5 text-xs font-medium text-agent-msg"
        data-testid="agent-sender-chip"
      >
        <Icon name="threads" size={12} stroke={2} />
        <span class="truncate">{i18n.t("agentMessage.chip", { title: resolvedTitle })}</span>
      </span>
    {/if}
    {#if hop > 1}
      <span class="font-mono text-2xs text-muted" data-testid="agent-message-hop">{i18n.t("agentMessage.hop", { hop })}</span>
    {/if}
    <span class="ms-auto text-2xs text-muted tabular-nums">{time(message.at)}</span>
  </header>
  <p class="mt-2 text-prose break-words whitespace-pre-wrap text-fg" dir="auto">
    {message.text}{#if streaming}<span class="ms-0.5 inline-block h-3 w-1.5 animate-pulse bg-agent-msg align-middle"></span>{/if}
  </p>
</article>
