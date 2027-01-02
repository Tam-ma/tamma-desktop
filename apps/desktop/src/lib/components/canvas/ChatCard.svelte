<!--
  One live card as a row of the main chat, where it happened among the messages: a
  requirements run, a debug or coding run, a tool approval, a caller-info notice or a question about the project's Git settings. The row
  keeps only which card it is; the card reads its current state from its store, so it stays
  answerable in place. A card whose data has gone renders nothing until the row drops out.
-->
<script lang="ts">
  import { devruns } from "../../devruns/devruns.svelte";
  import { requirements } from "../../requirements/requirements.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import type { ChatCardRow } from "../../workflows/chat-cards";
  import ApprovalCard from "./ApprovalCard.svelte";
  import CallerInfoCard from "./CallerInfoCard.svelte";
  import DevRunCard from "./DevRunCard.svelte";
  import GitPrograms from "../settings/GitPrograms.svelte";
  import ProjectClaudeExtensions from "../settings/ProjectClaudeExtensions.svelte";
  import RequirementsCard from "./RequirementsCard.svelte";

  let { row }: { row: ChatCardRow } = $props();

  const requirementsRun = $derived(row.card === "requirements" ? (requirements.runs.find((r) => r.runId === row.runId) ?? null) : null);
  const devRun = $derived(row.card === "devrun" ? (devruns.runs.find((r) => r.runId === row.runId) ?? null) : null);
  const approval = $derived(
    row.card === "approval" ? (daemon.approvals.find((a) => a.turnId === row.turnId && a.requestId === row.requestId) ?? null) : null,
  );
  const notice = $derived(row.card === "caller_info" ? (daemon.callerInfo.find((n) => n.id === row.noticeId) ?? null) : null);
  const project = $derived(approval ? (daemon.state.projects.find((p) => p.id === approval.projectId) ?? null) : null);

  function resolved(turnId: string, requestId: string): void {
    daemon.approvals = daemon.approvals.filter((a) => a.turnId !== turnId || a.requestId !== requestId);
  }
</script>

<!-- Padding, not margin, around the card so the row's measured height includes the gap. -->
<div class="thread-col py-0.5" data-chat-card={row.card}>
  {#if requirementsRun}
    <RequirementsCard run={requirementsRun} />
  {:else if devRun}
    <DevRunCard run={devRun} />
  {:else if approval}
    <ApprovalCard
      {approval}
      now={daemon.approvalTime}
      projectName={project?.name ?? null}
      projectRoot={project?.repoPath ?? null}
      projectId={approval.projectId || null}
      onResolved={() => resolved(approval.turnId, approval.requestId)}
    />
  {:else if notice}
    <CallerInfoCard {notice} />
  {:else if row.card === "git_programs"}
    <GitPrograms projectId={row.projectId} notice />
  {:else if row.card === "claude_extensions"}
    <ProjectClaudeExtensions projectId={row.projectId} notice />
  {/if}
</div>
