<!--
  Left Navigation (⌘B collapses to 0 px — the parent simply stops rendering
  it, so no icon rail remains). Scratch + Active Projects (one main orc thread
  each) + manually flagged Completed + T3-style bottom utility bar that opens
  the global views in the center zone.
-->
<script lang="ts">
  import { Collapsible } from "bits-ui";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type GlobalView } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ProjectRow from "./ProjectRow.svelte";

  interface Utility {
    view: Exclude<GlobalView, "orc">;
    label: string;
    title: string;
    icon: IconName;
    badge: number;
  }

  const utilities = $derived<Utility[]>([
    { view: "config", label: "Settings", title: "Settings · Config Studio", icon: "settings", badge: daemon.pendingProposals.length },
    { view: "providers", label: "Usage", title: "Usage · Providers & Quotas", icon: "gauge", badge: 0 },
    { view: "tasks", label: "Tasks", title: "Tasks · Linear / GitHub / Jira", icon: "kanban", badge: 0 },
    { view: "inbox", label: "Reading", title: "Reading Room inbox", icon: "book", badge: daemon.pendingDecisions.length },
  ]);
  const scratchActive = $derived(daemon.scratch !== null && daemon.state.activeProjectId === daemon.scratch.id && ui.view === "orc");
</script>

<nav class="flex h-full min-h-0 flex-col bg-surface" aria-label="Projects" data-testid="left-nav">
  <div class="min-h-0 flex-1 overflow-y-auto px-2 pt-2 pb-3">
    {#if daemon.scratch}
      <button
        type="button"
        class="mb-1 flex h-9 w-full items-center gap-2.5 rounded-lg px-2.5 text-left transition-colors {scratchActive ? 'bg-raised text-fg' : 'text-muted hover:bg-surface-2 hover:text-fg'}"
        aria-current={scratchActive ? "page" : undefined}
        onclick={() => {
          if (daemon.scratch) daemon.selectProject(daemon.scratch.id);
          ui.closeView();
        }}
      >
        <Icon name="circleDashed" size={16} />
        <span class="font-medium">Scratch</span>
      </button>
    {/if}

    <h2 class="eyebrow px-2.5 pt-3 pb-1.5">Active projects</h2>
    <ul class="space-y-0.5">
      {#each daemon.activeProjects as project (project.id)}
        <ProjectRow {project} />
      {:else}
        <li class="px-2.5 py-2 text-xs text-muted">
          {daemon.isLive ? "No projects in tammad yet — start one from the orc composer or the CLI." : "No active projects."}
        </li>
      {/each}
    </ul>

    <Collapsible.Root open={ui.completedOpen} onOpenChange={(o) => ui.setCompletedOpen(o)} class="mt-4">
      <Collapsible.Trigger class="eyebrow flex h-7 w-full items-center gap-1 rounded-md px-2 hover:bg-surface-2 hover:text-fg">
        <Icon name={ui.completedOpen ? "chevronDown" : "chevronRight"} size={14} />
        Completed ({daemon.completedProjects.length})
      </Collapsible.Trigger>
      <Collapsible.Content>
        <ul class="mt-0.5 space-y-0.5">
          {#each daemon.completedProjects as project (project.id)}
            <ProjectRow {project} />
          {:else}
            <li class="px-2.5 py-1.5 text-xs text-muted">Flag a project as completed to file it here.</li>
          {/each}
        </ul>
      </Collapsible.Content>
    </Collapsible.Root>
  </div>

  <div class="grid shrink-0 grid-cols-4 gap-1 border-t border-border p-1.5" role="toolbar" aria-label="Utilities">
    {#each utilities as u (u.view)}
      <button
        type="button"
        class="util"
        data-active={ui.view === u.view}
        aria-pressed={ui.view === u.view}
        title={u.title}
        aria-label="{u.label}{u.badge > 0 ? ` (${u.badge} pending)` : ''}"
        onclick={() => ui.openView(u.view)}
      >
        <span class="relative">
          <Icon name={u.icon} size={20} />
          {#if u.badge > 0}
            <span class="absolute -top-1.5 -right-2 flex h-4 min-w-4 items-center justify-center rounded-full bg-danger px-1 text-[10px] leading-none font-semibold text-white" aria-hidden="true">{u.badge}</span>
          {/if}
        </span>
        <span class="text-[11px] leading-none font-medium">{u.label}</span>
      </button>
    {/each}
  </div>
</nav>

<style>
  .util {
    display: flex;
    min-height: 3rem;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 0.3rem;
    border-radius: 0.5rem;
    color: var(--color-muted);
    transition:
      background 120ms ease,
      color 120ms ease,
      box-shadow 120ms ease;
  }
  .util:hover {
    color: var(--color-fg);
    background: var(--color-surface-2);
  }
  .util[data-active="true"] {
    color: var(--color-accent);
    background: var(--color-raised);
    box-shadow: inset 0 0 0 1px var(--color-border-strong);
  }
</style>
