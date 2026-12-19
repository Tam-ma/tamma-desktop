<script lang="ts">
  import type { Project } from "../../ipc/types";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { openChatQuestion } from "../../threads/navigate";
  import Icon from "../primitives/Icon.svelte";
  import StatusDot from "../primitives/StatusDot.svelte";

  let { project }: { project: Project } = $props();
  const active = $derived(daemon.state.activeProjectId === project.id && ui.view === "orc");
  const hasUnreadAgent = $derived(daemon.hasUnreadAgentMessages(project.id));
  const pending = $derived(project.pendingDecisions + (project.pendingQuestion ? 1 : 0));
  // A tool approval waiting on you for one of the project's turns (a coding run's, say) is a
  // decision waiting, whatever its run shows.
  const status = $derived(daemon.approvals.some((a) => a.projectId === project.id) ? "waiting_decision" : project.status);
  const tone = $derived(
    status === "running" ? "running" : status === "waiting_decision" ? "waiting" : "idle",
  );
  const statusLabel = $derived(
    status === "running" ? "Running" : status === "waiting_decision" ? "Waiting on decision" : "Idle",
  );
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function toggleCompleted(): Promise<void> {
    error = null;
    busy = true;
    try {
      const r = await daemon.setProjectCompleted(project.id, !project.completed);
      if (r.state !== "committed") error = r.reason ?? "not changed";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<li class="group relative">
  <button
    type="button"
    class="flex w-full items-start gap-2.5 rounded-control px-2 py-1.5 text-start {project.scratch ? '' : 'group-focus-within:pe-9 group-hover:pe-9'} transition-colors {active ? 'bg-active' : 'hover:bg-hover'}"
    aria-current={active ? "page" : undefined}
    data-testid="project-row-{project.id}"
    onclick={() => {
      if (project.pendingQuestion) return openChatQuestion(project.id, project.pendingQuestion.id);
      daemon.selectProject(project.id);
      ui.closeView();
    }}
  >
    <span class="pt-[5px]"><StatusDot {tone} label={statusLabel} /></span>
    <span class="min-w-0 flex-1">
      <span class="flex items-center gap-1.5">
        <span class="min-w-0 flex-1 truncate text-[13px] font-medium {project.completed || !active ? 'text-muted' : 'text-fg'}" title={project.name}>{project.name}</span>
        {#if hasUnreadAgent}
          <span
            class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
            data-testid="unread-agent-dot"
            role="img"
            aria-label="Unread message from agent"
            title="Unread message from agent"
          ></span>
        {/if}
      </span>
      {#if project.currentTask || project.activeSubThreads > 0 || pending > 0}
        <span class="mt-0.5 flex items-center gap-1.5">
          {#if project.pendingQuestion}
            <span class="min-w-0 flex-1 truncate text-xs font-medium text-warn">{i18n.t("decision.needsYou")}</span>
          {:else}
            <span class="min-w-0 flex-1 truncate text-xs {active ? 'text-muted' : 'text-faint'}">{project.currentTask ?? ""}</span>
          {/if}
          {#if project.activeSubThreads > 0}
            <span class="inline-flex shrink-0 items-center gap-0.5 text-2xs leading-4 text-faint tabular-nums" title="{project.activeSubThreads} sub-agents working"><Icon name="threads" size={10} stroke={2} />{project.activeSubThreads}</span>
          {/if}
          {#if pending > 0}
            <span class="inline-flex shrink-0 items-center gap-0.5 text-2xs leading-4 font-semibold text-warn tabular-nums" title="{pending} decisions waiting for you">
              <Icon name="vote" size={10} stroke={2.25} />{pending}
            </span>
          {/if}
        </span>
      {/if}
    </span>
  </button>
  {#if !project.scratch}
    <button
      type="button"
      class="icon-btn absolute end-1 top-1 opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 focus-visible:opacity-100"
      aria-label={project.completed ? `Re-activate ${project.name}` : `Mark ${project.name} completed`}
      title={project.completed ? "Re-activate (move back to Active)" : "Mark completed"}
      disabled={busy}
      data-testid="project-complete-{project.id}"
      onclick={() => void toggleCompleted()}
    ><Icon name={project.completed ? "rotateCcw" : "checkCircle"} size={16} /></button>
  {/if}
  {#if error}<p class="px-2.5 pb-1 text-2xs text-danger" role="alert">{error}</p>{/if}
</li>
