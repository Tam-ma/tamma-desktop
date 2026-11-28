<!--
  Left Navigation (⌘B collapses to 0 px — the parent simply stops rendering
  it, so no icon rail remains). Scratch + Active Projects (one main orc thread
  each) + manually flagged Completed + T3-style bottom utility bar.
-->
<script lang="ts">
  import { Collapsible } from "bits-ui";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import ProjectRow from "./ProjectRow.svelte";
</script>

<nav class="flex h-full min-h-0 flex-col bg-surface" aria-label="Projects" data-testid="left-nav">
  <div class="min-h-0 flex-1 overflow-y-auto p-2">
    {#if daemon.scratch}
      <button
        type="button"
        class="mb-2 flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left {daemon.state.activeProjectId === daemon.scratch.id ? 'bg-raised' : 'hover:bg-surface-2'}"
        onclick={() => daemon.scratch && daemon.selectProject(daemon.scratch.id)}
      >
        <span class="text-muted" aria-hidden="true">◌</span>
        <span class="font-medium">Scratch</span>
      </button>
    {/if}

    <h2 class="px-2 pt-1 pb-1 text-[10px] font-semibold tracking-wider text-muted uppercase">Active projects</h2>
    <ul class="space-y-0.5">
      {#each daemon.activeProjects as project (project.id)}
        <ProjectRow {project} />
      {/each}
    </ul>

    <Collapsible.Root open={ui.completedOpen} onOpenChange={(o) => ui.setCompletedOpen(o)} class="mt-3">
      <Collapsible.Trigger class="flex w-full items-center gap-1 px-2 py-1 text-[10px] font-semibold tracking-wider text-muted uppercase hover:text-fg">
        <span aria-hidden="true">{ui.completedOpen ? "▾" : "▸"}</span> Completed ({daemon.completedProjects.length})
      </Collapsible.Trigger>
      <Collapsible.Content>
        <ul class="space-y-0.5">
          {#each daemon.completedProjects as project (project.id)}
            <ProjectRow {project} />
          {:else}
            <li class="px-2 py-1 text-[11px] text-muted">Flag a project ✓ to file it here.</li>
          {/each}
        </ul>
      </Collapsible.Content>
    </Collapsible.Root>
  </div>

  <div class="grid shrink-0 grid-cols-4 border-t border-border p-1 text-[11px]" role="toolbar" aria-label="Utilities">
    <button type="button" class="util" title="Settings (Config Studio)" onclick={() => (ui.utility = "settings")}><span aria-hidden="true">⚙</span>Settings</button>
    <button type="button" class="util" title="Usage / Quotas" onclick={() => (ui.utility = "usage")}><span aria-hidden="true">⚡</span>Usage</button>
    <button type="button" class="util" title="Tasks (Linear / GitHub / Jira)" onclick={() => (ui.utility = "tasks")}><span aria-hidden="true">☑</span>Tasks</button>
    <button type="button" class="util" title="Reading Room" onclick={() => ui.openRight("lawh")}>
      <span aria-hidden="true">📖</span>Reading{#if daemon.pendingDecisions.length > 0}<span class="text-danger">·{daemon.pendingDecisions.length}</span>{/if}
    </button>
  </div>
</nav>

<style>
  .util {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.125rem;
    border-radius: 0.375rem;
    padding: 0.25rem 0;
    color: var(--color-muted);
  }
  .util:hover {
    color: var(--color-fg);
    background: var(--color-surface-2);
  }
</style>
