<!--
  Receiving-side bubble for a message sent by another agent thread
  (AGENT-THREAD-MESSAGING.md §3.3 / §4.5). Uses dedicated Quiet Studio
  agent-message tokens so it is visually distinct from user rows and never
  styled like a user bubble, with a clickable `From agent · <thread title>`
  chip linking to the sender thread.
-->
<script lang="ts">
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
  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
</script>

<article
  class="mx-4 my-1.5 rounded-lg border border-agent-msg-border border-l-2 border-l-agent-msg bg-agent-msg-surface px-3.5 py-2.5"
  aria-label="Message from agent {resolvedTitle}"
  data-testid="agent-message-bubble"
  data-sender-kind="agent"
  data-sender-thread-id={senderThreadId ?? undefined}
  data-hop={hop > 0 ? hop : undefined}
>
  <header class="flex flex-wrap items-center gap-2 text-xs">
    {#if senderThreadId}
      <button
        type="button"
        class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-agent-msg-border bg-bg/60 px-2.5 py-0.5 text-[11.5px] font-medium text-agent-msg transition-colors hover:bg-hover"
        title="Open thread {resolvedTitle}"
        data-testid="agent-sender-chip"
        onclick={() => onOpenThread(senderThreadId)}
      >
        <Icon name="threads" size={12} stroke={2} />
        <span class="truncate">From agent · {resolvedTitle}</span>
        <Icon name="arrowRight" size={11} stroke={2} />
      </button>
    {:else}
      <span
        class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-agent-msg-border bg-bg/60 px-2.5 py-0.5 text-[11.5px] font-medium text-agent-msg"
        data-testid="agent-sender-chip"
      >
        <Icon name="threads" size={12} stroke={2} />
        <span class="truncate">From agent · {resolvedTitle}</span>
      </span>
    {/if}
    {#if hop > 1}
      <span class="font-mono text-[10.5px] text-muted" data-testid="agent-message-hop">hop {hop}</span>
    {/if}
    <span class="ml-auto text-[11px] text-muted tabular-nums">{time(message.at)}</span>
  </header>
  <p class="mt-1.5 leading-relaxed break-words whitespace-pre-wrap text-fg">
    {message.text}{#if streaming}<span class="ml-0.5 inline-block h-3 w-1.5 animate-pulse bg-agent-msg align-middle"></span>{/if}
  </p>
</article>
