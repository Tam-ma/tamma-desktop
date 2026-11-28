<script lang="ts">
  import type { Project } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import StatusDot from "../primitives/StatusDot.svelte";

  let { project }: { project: Project } = $props();
  const active = $derived(daemon.state.activeProjectId === project.id);
  const tone = $derived(
    project.status === "running" ? "running" : project.status === "waiting_decision" ? "waiting" : "idle",
  );
  const statusLabel = $derived(
    project.status === "running" ? "running" : project.status === "waiting_decision" ? "waiting on decision" : "idle",
  );
  let error = $state<string | null>(null);

  async function toggleCompleted(): Promise<void> {
    error = null;
    try {
      const r = await daemon.setProjectCompleted(project.id, !project.completed);
      if (r.state !== "committed") error = r.reason ?? "not changed";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<li class="group relative">
  <button
    type="button"
    class="flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left {active ? 'bg-raised' : 'hover:bg-surface-2'}"
    aria-current={active ? "page" : undefined}
    onclick={() => daemon.selectProject(project.id)}
  >
    <span class="pt-1"><StatusDot {tone} label={statusLabel} /></span>
    <span class="min-w-0 flex-1">
      <span class="flex items-center gap-1.5">
        <span class="truncate font-medium {project.completed ? 'text-muted' : ''}">{project.name}</span>
        {#if project.activeSubThreads > 0}
          <span class="rounded bg-surface-2 px-1 text-[10px] text-muted" title="active sub-threads">{project.activeSubThreads}</span>
        {/if}
        {#if project.pendingDecisions > 0}
          <span class="rounded bg-danger/20 px-1 text-[10px] text-danger" title="pending decisions">⚑{project.pendingDecisions}</span>
        {/if}
      </span>
      <span class="block truncate text-[11px] text-muted">{project.currentTask}</span>
    </span>
  </button>
  <button
    type="button"
    class="absolute top-1.5 right-1 hidden rounded px-1 text-[10px] text-muted group-focus-within:block group-hover:block hover:text-fg"
    aria-label={project.completed ? `Re-activate ${project.name}` : `Mark ${project.name} completed`}
    title={project.completed ? "Re-activate" : "Mark completed"}
    onclick={() => void toggleCompleted()}
  >{project.completed ? "↺" : "✓"}</button>
  {#if error}<p class="px-2 text-[10px] text-danger" role="alert">{error}</p>{/if}
</li>
