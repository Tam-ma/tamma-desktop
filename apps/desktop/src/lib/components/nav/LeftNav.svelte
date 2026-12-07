<!--
  Sidebar (visual system §5.1). ⌘B collapses it to 0 px — the parent simply
  stops rendering it, so no icon rail remains. Top to bottom: a header that is
  part of the window's title-bar row (drag region; on macOS it leaves room for
  the traffic lights), search (⌘K), Scratch, projects, the manually flagged
  Completed section and the app-level destinations pinned at the bottom.
-->
<script lang="ts">
  import { openAddProject } from "../../shell/new-project.svelte";
  import { Collapsible } from "bits-ui";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import OngoingWorkflows from "./OngoingWorkflows.svelte";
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
      title: "Tasks from Linear, GitHub and Jira",
      icon: "tasks",
      badge: 0,
      active: ui.view === "tasks",
      onClick: () => ui.openView("tasks"),
    },
    {
      id: "inbox",
      label: "Reading",
      title: "Decisions waiting for you",
      icon: "book",
      badge: daemon.pendingDecisions.length + daemon.approvals.length,
      active: ui.view === "inbox",
      onClick: () => ui.openView("inbox"),
    },
    {
      id: "settings",
      label: "Settings",
      title: "Settings · providers, git, agents, appearance and more",
      icon: "settings",
      badge: daemon.pendingProposals.length,
      active: inSettings,
      onClick: () => (inSettings ? ui.closeView() : ui.showSettings(ui.settingsSection, ui.settingsPage)),
    },
  ]);
  // Traffic lights sit at the physical top-left: over this header only when the
  // sidebar is on the left (left-to-right languages). See TitleBar for the rest.
  const lightsHere = $derived(windowChrome.trafficLights && i18n.dir === "ltr");
  const scratchActive = $derived(daemon.scratch !== null && daemon.state.activeProjectId === daemon.scratch.id && ui.view === "orc");
</script>

<nav class="flex h-full min-h-0 flex-col bg-chrome" aria-label="Projects" data-testid="left-nav">
  <div class="flex shrink-0 items-center gap-2 pe-1.5 {lightsHere ? '' : 'ps-3.5'}" style:height="var(--titlebar-height)" data-testid="sidebar-header" data-tauri-drag-region>
    {#if lightsHere}
      <span class="shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
    {:else}
      <span class="text-[13px] font-semibold tracking-tight" data-tauri-drag-region>Tamma</span>
    {/if}
    <span class="flex-1 self-stretch" data-tauri-drag-region></span>
    <button type="button" class="icon-btn" aria-pressed={ui.showLeft} aria-label="Toggle left navigation ({SHORTCUT_LABELS.toggleLeft})" title="Hide sidebar · {SHORTCUT_LABELS.toggleLeft}" onclick={() => ui.toggleLeft()} data-testid="sidebar-hide"><Icon name="sbLeft" size={17} filled={ui.showLeft} /></button>
  </div>

  <div class="shrink-0 px-2 pb-1">
    <button
      type="button"
      class="nav-row !text-faint hover:!text-fg"
      onclick={() => (ui.paletteOpen = true)}
      aria-label="Jump to project, thread or command ({SHORTCUT_LABELS.openPalette})"
      data-testid="nav-search"
    >
      <Icon name="search" size={15} />
      <span class="flex-1 text-start">Search</span>
      <span class="kbd">{SHORTCUT_LABELS.openPalette}</span>
    </button>
  </div>

  <div class="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
    {#if daemon.scratch}
      <button
        type="button"
        class="nav-row"
        data-active={scratchActive}
        aria-current={scratchActive ? "page" : undefined}
        data-testid="nav-scratch"
        onclick={() => {
          if (daemon.scratch) daemon.selectProject(daemon.scratch.id);
          ui.closeView();
        }}
      >
        <Icon name="circleDashed" size={15} />
        <span class="font-medium">Scratch</span>
        <span class="ms-auto text-2xs text-faint">no project</span>
      </button>
    {/if}

    <OngoingWorkflows />

    <div class="mt-4 flex items-center justify-between">
      <h2 class="eyebrow flex h-7 items-center gap-1.5 px-2">
        Projects <span class="text-dim tabular-nums">{daemon.activeProjects.length}</span>
      </h2>
      <div class="flex items-center">
        <button class="icon-btn" aria-label={i18n.t("palette.newProject")} title={i18n.t("palette.newProject")} disabled={!daemon.isLive} onclick={() => openAddProject("new")} data-testid="nav-new-project"><Icon name="sparkles" size={14}/></button>
        <button class="icon-btn" aria-label={i18n.t("project.add")} title={i18n.t("project.add")} disabled={!daemon.isLive} onclick={() => openAddProject()} data-testid="nav-add-project"><Icon name="plus" size={14}/></button>
      </div>
    </div>
    <ul class="space-y-px">
      {#each daemon.activeProjects as project (project.id)}
        <ProjectRow {project} />
      {:else}
        <li class="px-2 py-1.5 text-xs text-dim">
          <div class="flex flex-wrap gap-1.5">
            <button class="btn btn-sm" disabled={!daemon.isLive} onclick={() => openAddProject()} data-testid="nav-add-first-project">{i18n.t("project.cta")}</button>
            <button class="btn btn-sm" disabled={!daemon.isLive} onclick={() => openAddProject("new")} data-testid="nav-new-first-project">{i18n.t("project.option.new")}</button>
          </div>
        </li>
      {/each}
    </ul>

    <Collapsible.Root open={ui.completedOpen} onOpenChange={(o) => ui.setCompletedOpen(o)} class="mt-4">
      <Collapsible.Trigger data-testid="nav-completed-toggle" class="eyebrow flex h-7 w-full items-center gap-1.5 rounded-control px-2 transition-colors hover:text-fg">
        <Icon name="chevronRight" size={12} class="transition-transform duration-200 {ui.completedOpen ? 'rotate-90' : ''}" />
        Completed ({daemon.completedProjects.length})
      </Collapsible.Trigger>
      <Collapsible.Content>
        <ul class="mt-px space-y-px">
          {#each daemon.completedProjects as project (project.id)}
            <ProjectRow {project} />
          {:else}
            <li class="px-2 py-1.5 text-xs text-dim">Mark a project as completed to file it here.</li>
          {/each}
        </ul>
      </Collapsible.Content>
    </Collapsible.Root>
  </div>

  <div class="flex shrink-0 flex-col gap-px border-t border-line px-2 py-2" role="toolbar" aria-label="Global views">
    {#each utilities as u (u.id)}
      <button
        type="button"
        class="nav-row"
        data-active={u.active}
        aria-pressed={u.active}
        title={u.title}
        aria-label="{u.label}{u.badge > 0 ? ` (${u.badge} pending)` : ''}"
        data-testid="nav-view-{u.id}"
        onclick={u.onClick}
      >
        <Icon name={u.icon} size={15} stroke={1.75} />
        <span class="min-w-0 flex-1 truncate text-start">{u.label}</span>
        {#if u.badge > 0}
          <span class="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-accent px-1.5 text-2xs leading-none font-semibold text-on-accent tabular-nums" aria-hidden="true">{u.badge}</span>
        {/if}
      </button>
    {/each}
  </div>
</nav>
