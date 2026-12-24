<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { Project } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import StatusDot from "../primitives/StatusDot.svelte";

  let { project }: { project: Project } = $props();
  const active = $derived(daemon.state.activeProjectId === project.id && ui.view === "orc");
  const hasUnreadAgent = $derived(daemon.hasUnreadAgentMessages(project.id));
  const tone = $derived(
    project.status === "running" ? "running" : project.status === "waiting_decision" ? "waiting" : "idle",
  );
  const statusLabel = $derived(
    project.status === "running" ? i18n.t("project.status.running") : project.status === "waiting_decision" ? i18n.t("project.status.waiting") : i18n.t("project.status.idle"),
  );
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function toggleCompleted(): Promise<void> {
    error = null;
    busy = true;
    try {
      const r = await daemon.setProjectCompleted(project.id, !project.completed);
      if (r.state !== "committed") error = r.reason ?? i18n.t("project.notChanged");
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
    onclick={() => {
      daemon.selectProject(project.id);
      ui.closeView();
    }}
  >
    <span class="pt-[5px]"><StatusDot {tone} label={statusLabel} /></span>
    <span class="min-w-0 flex-1">
      <span class="flex items-center gap-1.5">
        <span class="min-w-0 flex-1 truncate text-[13px] font-medium {project.completed || !active ? 'text-muted' : 'text-fg'}" title={project.name} dir="auto">{project.name}</span>
        {#if hasUnreadAgent}
          <span
            class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
            data-testid="unread-agent-dot"
            role="img"
            aria-label={i18n.t("agentMessage.unread")}
            title={i18n.t("agentMessage.unread")}
          ></span>
        {/if}
      </span>
      {#if project.currentTask || project.activeSubThreads > 0 || project.pendingDecisions > 0}
        <span class="mt-0.5 flex items-center gap-1.5">
          <span class="min-w-0 flex-1 truncate text-xs {active ? 'text-muted' : 'text-faint'}" dir="auto">{project.currentTask ?? ""}</span>
          {#if project.activeSubThreads > 0}
            <span class="inline-flex shrink-0 items-center gap-0.5 text-2xs leading-4 text-faint tabular-nums" title={i18n.t("project.agentsWorking", { count: project.activeSubThreads })}><Icon name="threads" size={10} stroke={2} />{i18n.number(project.activeSubThreads)}</span>
          {/if}
          {#if project.pendingDecisions > 0}
            <span class="inline-flex shrink-0 items-center gap-0.5 text-2xs leading-4 font-semibold text-warn tabular-nums" title={i18n.t("project.decisionsWaiting", { count: project.pendingDecisions })}>
              <Icon name="vote" size={10} stroke={2.25} />{i18n.number(project.pendingDecisions)}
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
      aria-label={project.completed ? i18n.t("project.reactivate", { name: project.name }) : i18n.t("project.complete", { name: project.name })}
      title={project.completed ? i18n.t("project.reactivateTitle") : i18n.t("project.completeTitle")}
      disabled={busy}
      onclick={() => void toggleCompleted()}
    ><Icon name={project.completed ? "rotateCcw" : "checkCircle"} size={16} /></button>
  {/if}
  {#if error}<p class="px-2.5 pb-1 text-2xs text-danger" role="alert">{error}</p>{/if}
</li>
