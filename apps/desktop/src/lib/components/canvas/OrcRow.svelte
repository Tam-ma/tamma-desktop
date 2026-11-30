<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import type { OrcItem } from "../../ipc/types";
  import { ui } from "../../stores/ui.svelte";
  import AgentMessageBubble from "./AgentMessageBubble.svelte";
  import AgentMessageRow from "./AgentMessageRow.svelte";
  import InterventionCard from "./InterventionCard.svelte";

  let { item }: { item: OrcItem } = $props();

  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
</script>

{#if item.kind === "divider"}
  <div class="flex items-center gap-3 px-4 py-3 text-[11px] tracking-wide text-muted uppercase" role="separator" data-task-id={item.taskId}>
    <span class="h-px flex-1 bg-border"></span>
    <span>{item.label} · {time(item.at)}</span>
    <span class="h-px flex-1 bg-border"></span>
  </div>
{:else if item.kind === "message" && item.senderKind === "agent"}
  <AgentMessageBubble message={item} />
{:else if item.kind === "message"}
  <article class="flex gap-3 px-4 py-1.5" aria-label="{item.author === "orc" ? i18n.t("chat.assistant") : item.author} message">
    <span class="w-8 shrink-0 pt-0.5 text-right text-xs font-semibold {item.role === 'orc' ? 'text-accent' : 'text-muted'}">{item.author === "orc" ? i18n.t("chat.assistant") : item.author}</span>
    <div class="min-w-0 flex-1">
      <p class="leading-relaxed break-words whitespace-pre-wrap">{item.failure ? i18n.t(item.failure === "provider_turn.no_ready_provider" ? "chat.noProvider" : item.failure === "cancelled" ? "chat.stopped" : "chat.unavailable") : item.text}{#if item.streaming}<span class="ml-0.5 inline-block h-3 w-1.5 animate-pulse bg-accent align-middle"></span>{/if}</p>
      <span class="text-[11px] text-muted">{time(item.at)}</span>
    </div>
  </article>
{:else if item.kind === "agent_sent" || item.kind === "agent_wait"}
  <AgentMessageRow {item} />
{:else if item.kind === "intervention"}
  <InterventionCard card={item} />
{:else if item.kind === "decision"}
  <div class="mx-4 my-1.5 ml-14 flex items-center gap-3 rounded-md border px-3 py-2 text-xs {item.severity === 'always_escalate' ? 'border-danger/60 bg-danger/5' : 'border-warn/50 bg-warn/5'}">
    <Icon name={item.severity === "always_escalate" ? "alert" : "flag"} size={14} class="shrink-0 {item.severity === 'always_escalate' ? 'text-danger' : 'text-warn'}" />
    <span class="min-w-0 flex-1">{item.title}</span>
    <button type="button" class="btn btn-sm shrink-0" onclick={() => { ui.focusDecision = item.decisionId; ui.openRight("lawh"); }}><Icon name="vote" size={13} />Decide in Lawh</button>
  </div>
{/if}
