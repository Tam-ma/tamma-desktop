<!--
  An agent never asks the person directly: its ask goes to the Orchestrator, and when a person
  is needed the card is in the main chat. The agent's side only says it is waiting on the
  Orchestrator, with a link to that card, and offers no buttons.
-->
<script lang="ts">
  import { openChatApprovalCard } from "../../approvals/anchor";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { projectId }: { projectId: string | null } = $props();
  const asks = $derived(daemon.approvals.filter((a) => a.projectId === projectId && a.subThreadId !== null));
</script>

{#each asks as ask (ask.turnId + "/" + ask.requestId)}
  <div class="my-1.5 flex items-center gap-2 rounded-lg border border-line bg-surface-2 px-3 py-2 text-xs" role="status" data-testid="agent-waiting-on-orchestrator" data-approval-turn={ask.turnId} data-approval-request={ask.requestId}>
    <Icon name="clock" size={13} class="shrink-0 text-muted" />
    <span class="min-w-0 flex-1 truncate">
      {i18n.t("dock.waitingOnOrchestrator", { agent: ask.routing?.role ? `@${ask.routing.role}` : i18n.t("approval.askedBy.agent"), tool: ask.toolName })}
    </span>
    <button type="button" class="btn btn-sm btn-ghost !h-6 !px-2 text-2xs" onclick={() => openChatApprovalCard(document, ask)} data-testid="agent-waiting-open-card">
      {i18n.t("dock.waitingOnOrchestrator.open")}
    </button>
  </div>
{/each}
