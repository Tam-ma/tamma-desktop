<!--
  Conversation card for a project-to-project message on this computer or
  another of the user's paired computers.
  - Inbound messages show "From <project> on <computer>".
  - Queued offline messages show "Waiting for <computer> to come online".
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { PeerMessageItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { item }: { item: PeerMessageItem } = $props();

  const projectName = (id: string) => daemon.state.projects.find((p) => p.id === id)?.name ?? id;
  const fromProject = $derived(projectName(item.fromProjectId));
  const toProject = $derived(projectName(item.toProjectId));
  const heading = $derived(
    item.direction === "inbound"
      ? i18n.t("peer.fromProjectOnComputer", { project: fromProject, computer: item.fromComputer })
      : i18n.t("peer.toProjectOnComputer", { project: toProject, computer: item.toComputer }),
  );
  const statusText = $derived.by(() => {
    switch (item.status) {
      case "queued_offline":
        return i18n.t("peer.waitingForComputer", { computer: item.toComputer });
      case "pending_approval":
        return i18n.t("peer.status.pendingApproval");
      case "sent":
        return i18n.t("peer.status.sent");
      case "acked":
        return i18n.t("peer.status.delivered");
      case "replied":
        return i18n.t("peer.status.replied");
      case "timed_out":
        return i18n.t("peer.status.timedOut");
      case "rejected":
        return i18n.t("peer.status.rejected");
    }
  });
  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
</script>

<article
  class="rounded-card border border-agent-msg-border/60 border-l-2 border-l-agent-msg bg-agent-msg-surface px-4 py-3"
  aria-label={heading}
  data-testid="peer-message-row"
  data-direction={item.direction}
  data-status={item.status}
  data-message-id={item.messageId}
>
  <header class="flex flex-wrap items-center gap-2 text-xs">
    <span
      class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-agent-msg-border bg-bg/60 px-2.5 py-0.5 text-xs font-medium text-agent-msg"
      data-testid="peer-message-origin"
    >
      <Icon name={item.remote ? "monitor" : "message"} size={12} stroke={2} />
      <span class="truncate">{heading}</span>
    </span>
    {#if item.status === "queued_offline"}
      <span
        class="inline-flex items-center gap-1.5 text-xs text-warn"
        role="status"
        data-testid="peer-message-waiting"
      >
        <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-warn" aria-hidden="true"></span>
        {statusText}
      </span>
    {:else}
      <span
        class="text-2xs font-medium {item.status === 'timed_out' || item.status === 'rejected' ? 'text-warn' : item.status === 'replied' ? 'text-ok' : 'text-muted'}"
        data-testid="peer-message-status"
      >
        {statusText}
      </span>
    {/if}
    <span class="ml-auto text-2xs text-muted tabular-nums">{time(item.at)}</span>
  </header>
  {#if item.text}
    <p class="mt-2 text-prose break-words whitespace-pre-wrap text-fg" data-testid="peer-message-text">
      {item.text}
    </p>
  {/if}
  {#if item.reply}
    <p class="mt-1.5 border-t border-line pt-1.5 text-xs text-muted break-words whitespace-pre-wrap" data-testid="peer-message-reply">
      {item.reply}
    </p>
  {/if}
</article>
