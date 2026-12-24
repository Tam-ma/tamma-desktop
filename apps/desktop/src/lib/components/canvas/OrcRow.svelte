<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import type { OrcItem } from "../../ipc/types";
  import { ui } from "../../stores/ui.svelte";
  import AgentMessageBubble from "./AgentMessageBubble.svelte";
  import AgentMessageRow from "./AgentMessageRow.svelte";
  import InterventionCard from "./InterventionCard.svelte";

  let { item }: { item: OrcItem } = $props();

  const time = (at: number) => i18n.time(at);
</script>

{#if item.kind === "divider"}
  <div class="thread-col flex items-center gap-3 pt-5 pb-3 text-xs text-faint" role="separator" data-task-id={item.taskId}>
    <span class="h-px flex-1 bg-line"></span>
    <span>{item.label} · {time(item.at)}</span>
    <span class="h-px flex-1 bg-line"></span>
  </div>
{:else if item.kind === "message" && item.senderKind === "agent"}
  <div class="thread-col py-1.5"><AgentMessageBubble message={item} /></div>
{:else if item.kind === "message" && item.role === "user"}
  <!-- Your message: a soft bubble on the end edge (visual system §5.2). -->
  <article class="group thread-col flex flex-col items-end pt-2" aria-label={i18n.t("chat.messageFrom", { author: item.author })} data-role={item.role}>
    <p class="max-w-[85%] rounded-bubble bg-bubble px-4 py-2.5 text-prose break-words whitespace-pre-wrap" dir="auto">{item.text}</p>
    <span class="mt-0.5 px-1 text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "message"}
  <!-- The reply: plain prose, no bubble and no author gutter. -->
  <article class="group thread-col pt-2" aria-label={i18n.t("chat.messageFrom", { author: item.author === "orc" ? i18n.t("chat.assistant") : item.author })} data-role={item.role}>
    <p class="text-prose break-words whitespace-pre-wrap {item.failure ? 'text-muted' : ''}" dir="auto">{item.failure ? i18n.t(item.failure === "provider_turn.no_ready_provider" ? "chat.noProvider" : item.failure === "cancelled" ? "chat.stopped" : "chat.unavailable") : item.text}{#if item.streaming}<span class="ms-0.5 inline-block h-4 w-0.5 animate-pulse rounded-full bg-accent align-middle"></span>{/if}</p>
    <span class="mt-0.5 block text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "agent_sent" || item.kind === "agent_wait"}
  <div class="thread-col py-1"><AgentMessageRow {item} /></div>
{:else if item.kind === "intervention"}
  <div class="thread-col"><InterventionCard card={item} /></div>
{:else if item.kind === "decision"}
  <div class="thread-col py-1.5">
    <div class="flex items-center gap-3 rounded-card border border-line bg-surface px-3.5 py-2.5 text-[13px]">
      <Icon name={item.severity === "always_escalate" ? "alert" : "flag"} size={15} class="shrink-0 {item.severity === 'always_escalate' ? 'text-danger' : 'text-warn'}" />
      <span class="min-w-0 flex-1" dir="auto">{item.title}</span>
      <button type="button" class="btn btn-sm shrink-0" onclick={() => { ui.focusDecision = item.decisionId; ui.openRight("lawh"); }}><Icon name="vote" size={13} />{i18n.t("chat.reviewDecide")}</button>
    </div>
  </div>
{/if}
