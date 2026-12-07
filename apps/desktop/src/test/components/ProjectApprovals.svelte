<!--
  Test stand-in for the main chat's approval and caller-info rows: a project's pending
  approvals (optionally one sub-thread's) and caller-info notices, each rendered by the same
  `ChatCard` row the thread uses, without the virtualized stream around them.
-->
<script lang="ts">
  import ChatCard from "../../lib/components/canvas/ChatCard.svelte";
  import { daemon } from "../../lib/stores/daemon.svelte";
  import { chatCardRows } from "../../lib/workflows/chat-cards";

  let { projectId, subThreadId }: { projectId: string | null; subThreadId?: string | null } = $props();
  const rows = $derived(
    chatCardRows({
      requirements: [],
      devruns: [],
      approvals: daemon.approvals.filter((a) => a.projectId === projectId && (subThreadId === undefined || a.subThreadId === subThreadId)),
      callerInfo: subThreadId === undefined || subThreadId === null ? daemon.callerInfo.filter((n) => n.projectId === projectId) : [],
    }),
  );
</script>

<div data-chat-thread>
  {#each rows as row (row.id)}
    <ChatCard {row} />
  {/each}
</div>
