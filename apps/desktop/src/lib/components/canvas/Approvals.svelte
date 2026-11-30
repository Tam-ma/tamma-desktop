<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import ApprovalCard from "./ApprovalCard.svelte";
  let { projectId, subThreadId }: { projectId: string | null; subThreadId?: string | null } = $props();
  const project = $derived(daemon.state.projects.find((p) => p.id === projectId) ?? null);
</script>

{#each daemon.approvals.filter(a => a.projectId === projectId && (subThreadId === undefined || a.subThreadId === subThreadId)) as approval (approval.turnId + "/" + approval.requestId)}
  <ApprovalCard {approval} now={daemon.approvalTime} projectName={project?.name ?? null} projectRoot={project?.repoPath ?? null} onResolved={() => {
    daemon.approvals = daemon.approvals.filter(a => a.turnId !== approval.turnId || a.requestId !== approval.requestId);
  }} />
{/each}
