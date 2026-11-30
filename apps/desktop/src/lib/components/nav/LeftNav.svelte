<!--
  Left Navigation, Quiet Studio (⌘B collapses to 0 px — the parent simply
  stops rendering it, so no icon rail remains). Jump bar (⌘K), Scratch,
  Active Projects (one main orc thread each), the manually flagged Completed
  section and the 4 global-view buttons in the bottom bar (19 px stroke icons).
-->
<script lang="ts">
  import { Collapsible } from "bits-ui";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ProjectRow from "./ProjectRow.svelte";

  interface Utility {
    id: string;
    label: string;
    title: string;
    icon: IconName;
    badge: number;
    active: boolean;
    onClick: () => void;
  }

  const inSettings = $derived(ui.view === "config" || ui.view === "preferences");
  const utilities = $derived<Utility[]>([
    {
      id: "providers-settings",
      label: "Providers",
      title: "Configure AI providers, API keys & local models",
      icon: "cpu",
      badge: 0,
      active: inSettings && ui.settingsSection === "providers",
      onClick: () => ui.openSettings("providers"),
    },
    {
      id: "usage",
      label: "Usage",
      title: `Usage & Limits · ${SHORTCUT_LABELS.openUsage}`,
      icon: "usage",
      badge: 0,
      active: ui.view === "providers",
      onClick: () => ui.openView("providers"),
    },
    {
      id: "tasks",
      label: "Tasks",
      title: "Tasks · Linear / GitHub / Jira",
      icon: "tasks",
      badge: 0,
      active: ui.view === "tasks",
      onClick: () => ui.openView("tasks"),
    },
    {
      id: "inbox",
      label: "Reading",
      title: "Reading Room inbox",
      icon: "book",
      badge: daemon.pendingDecisions.length,
      active: ui.view === "inbox",
      onClick: () => ui.openView("inbox"),
    },
    {
      id: "settings",
      label: "Settings",
      title: "Settings · Providers, Routing, Appearance & Keybindings",
      icon: "settings",
      badge: daemon.pendingProposals.length,
      active: inSettings && ui.settingsSection !== "providers",
      onClick: () => ui.openView("config"),
    },
  ]);
  const scratchActive = $derived(daemon.scratch !== null && daemon.state.activeProjectId === daemon.scratch.id && ui.view === "orc");
</script>

<nav class="flex h-full min-h-0 flex-col bg-chrome" aria-label="Projects" data-testid="left-nav">
  <div class="shrink-0 px-2.5 pt-2.5 pb-1">
    <button
      type="button"
      class="flex h-[30px] w-full items-center gap-2 rounded-lg border border-border bg-surface-2 pr-1.5 pl-2.5 text-[12.5px] text-faint transition-colors hover:border-border-strong hover:text-muted"
      onclick={() => (ui.paletteOpen = true)}
      aria-label="Jump to project, thread or command ({SHORTCUT_LABELS.openPalette})"
    >
      <Icon name="search" size={14} />
      <span class="flex-1 text-left">Jump to…</span>
      <span class="kbd">{SHORTCUT_LABELS.openPalette}</span>
    </button>
  </div>

  <div class="min-h-0 flex-1 overflow-y-auto px-2 pt-1.5 pb-2.5">
    {#if daemon.scratch}
      <button
        type="button"
        class="flex h-[30px] w-full items-center gap-[9px] rounded-[7px] px-2 text-left text-[13px] transition-colors {scratchActive ? 'bg-active text-fg' : 'text-muted hover:bg-hover hover:text-fg'}"
        aria-current={scratchActive ? "page" : undefined}
        onclick={() => {
          if (daemon.scratch) daemon.selectProject(daemon.scratch.id);
          ui.closeView();
        }}
      >
        <Icon name="circleDashed" size={15} />
        <span class="font-medium">Scratch</span>
        <span class="ml-auto text-[11px] text-faint">no repo</span>
      </button>
    {/if}

    <h2 class="eyebrow mt-3.5 flex h-7 items-center gap-1.5 px-2">
      Active projects <span class="font-medium text-dim tabular-nums">{daemon.activeProjects.length}</span>
    </h2>
    <ul class="space-y-px">
      {#each daemon.activeProjects as project (project.id)}
        <ProjectRow {project} />
      {:else}
        <li class="px-2 py-1.5 text-[11.5px] text-dim">
          {daemon.isLive ? "No projects in tammad yet — start one from the orc composer or the CLI." : "No active projects."}
        </li>
      {/each}
    </ul>

    <Collapsible.Root open={ui.completedOpen} onOpenChange={(o) => ui.setCompletedOpen(o)} class="mt-3.5">
      <Collapsible.Trigger class="eyebrow flex h-7 w-full items-center gap-1.5 rounded-md px-2 hover:text-muted">
        <Icon name="chevronRight" size={12} class="transition-transform duration-200 {ui.completedOpen ? 'rotate-90' : ''}" />
        Completed ({daemon.completedProjects.length})
      </Collapsible.Trigger>
      <Collapsible.Content>
        <ul class="mt-px space-y-px">
          {#each daemon.completedProjects as project (project.id)}
            <ProjectRow {project} />
          {:else}
            <li class="px-2 py-1.5 text-[11.5px] text-dim">Flag a project as completed to file it here.</li>
          {/each}
        </ul>
      </Collapsible.Content>
    </Collapsible.Root>
  </div>

  <div class="flex shrink-0 flex-col gap-0.5 border-t border-border px-2 py-2" role="toolbar" aria-label="Global views">
    {#each utilities as u (u.id)}
      <button
        type="button"
        class="nb-row"
        data-active={u.active}
        aria-pressed={u.active}
        title={u.title}
        aria-label="{u.label}{u.badge > 0 ? ` (${u.badge} pending)` : ''}"
        onclick={u.onClick}
      >
        <Icon name={u.icon} size={15} stroke={1.75} />
        <span class="min-w-0 flex-1 truncate text-start">{u.label}</span>
        {#if u.badge > 0}
          <span class="nb-badge" aria-hidden="true">{u.badge}</span>
        {/if}
      </button>
    {/each}
  </div>
</nav>

<style>
  .nb-row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 29px;
    padding: 0 8px;
    border-radius: 7px;
    font-size: 12.5px;
    font-weight: 500;
    color: var(--color-muted);
    transition:
      background 140ms ease,
      color 140ms ease;
  }
  .nb-row:hover {
    background: var(--color-hover);
    color: var(--color-fg);
  }
  .nb-row[data-active="true"] {
    background: color-mix(in srgb, var(--color-accent) 16%, transparent);
    color: var(--color-accent-2);
  }
  .nb-badge {
    display: grid;
    place-items: center;
    min-width: 17px;
    height: 17px;
    padding: 0 5px;
    border-radius: 999px;
    background: var(--color-accent);
    color: #fff;
    font-size: 10px;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
  }
</style>
