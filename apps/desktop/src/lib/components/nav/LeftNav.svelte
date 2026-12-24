<!--
  Sidebar (visual system §5.1). ⌘B collapses it to 0 px — the parent simply
  stops rendering it, so no icon rail remains. Top to bottom: a header that is
  part of the window's title-bar row (drag region; on macOS it leaves room for
  the traffic lights), search (⌘K), Scratch, projects, the manually flagged
  Completed section and the app-level destinations pinned at the bottom.
-->
<script lang="ts">
  import { Collapsible } from "bits-ui";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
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
      id: "usage",
      label: i18n.t("usageLimits.tab.usage"),
      title: i18n.t("nav.usage.title", { keys: i18n.ltr(SHORTCUT_LABELS.openUsage) }),
      icon: "usage",
      badge: 0,
      active: ui.view === "providers",
      onClick: () => ui.openView("providers"),
    },
    {
      id: "tasks",
      label: i18n.t("view.tasks.title"),
      title: i18n.t("nav.tasks.title"),
      icon: "tasks",
      badge: 0,
      active: ui.view === "tasks",
      onClick: () => ui.openView("tasks"),
    },
    {
      id: "inbox",
      label: i18n.t("nav.reading"),
      title: i18n.t("nav.reading.title"),
      icon: "book",
      badge: daemon.pendingDecisions.length,
      active: ui.view === "inbox",
      onClick: () => ui.openView("inbox"),
    },
    {
      id: "settings",
      label: i18n.t("view.settings.title"),
      title: i18n.t("nav.settings.title"),
      icon: "settings",
      badge: daemon.pendingProposals.length,
      active: inSettings,
      onClick: () => (inSettings ? ui.closeView() : ui.showSettings(ui.settingsSection, ui.settingsPage)),
    },
  ]);
  // Traffic lights sit at the physical top-left: over this header only when the
  // sidebar is on the left (left-to-right languages). See TitleBar for the rest.
  const lightsHere = $derived(windowChrome.trafficLights && i18n.dir === "ltr");
  // Windows and Linux window buttons stay at the physical top-right. Right-to-left
  // the sidebar is on that side, so this header leaves room for them.
  const controlsHere = $derived(windowChrome.customControls && i18n.dir === "rtl");
  const scratchActive = $derived(daemon.scratch !== null && daemon.state.activeProjectId === daemon.scratch.id && ui.view === "orc");
</script>

<nav class="flex h-full min-h-0 flex-col bg-chrome" aria-label={i18n.t("nav.projects")} data-testid="left-nav">
  <div class="flex shrink-0 items-center gap-2 pe-1.5 {lightsHere || controlsHere ? '' : 'ps-3.5'}" style:height="var(--titlebar-height)" data-testid="sidebar-header" data-tauri-drag-region>
    {#if lightsHere}
      <span class="shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
    {:else if controlsHere}
      <span class="shrink-0 self-stretch" style:width="var(--window-controls-inset)" data-testid="window-controls-inset" data-tauri-drag-region></span>
    {:else}
      <span class="text-[13px] font-semibold tracking-tight" data-tauri-drag-region>{i18n.t("chat.assistant")}</span>
    {/if}
    <span class="flex-1 self-stretch" data-tauri-drag-region></span>
    <button type="button" class="icon-btn" aria-pressed={ui.showLeft} aria-label={i18n.t("titlebar.sidebar", { keys: SHORTCUT_LABELS.toggleLeft })} title={i18n.t("titlebar.hideSidebar", { keys: i18n.ltr(SHORTCUT_LABELS.toggleLeft) })} onclick={() => ui.toggleLeft()}><Icon name="sbLeft" size={17} filled={ui.showLeft} class="rtl:-scale-x-100" /></button>
  </div>

  <div class="shrink-0 px-2 pb-1">
    <button
      type="button"
      class="nav-row !text-faint hover:!text-fg"
      onclick={() => (ui.paletteOpen = true)}
      aria-label={i18n.t("nav.searchLabel", { keys: SHORTCUT_LABELS.openPalette })}
    >
      <Icon name="search" size={15} />
      <span class="flex-1 text-start">{i18n.t("nav.search")}</span>
      <kbd class="kbd">{SHORTCUT_LABELS.openPalette}</kbd>
    </button>
  </div>

  <div class="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
    {#if daemon.scratch}
      <button
        type="button"
        class="nav-row"
        data-active={scratchActive}
        aria-current={scratchActive ? "page" : undefined}
        onclick={() => {
          if (daemon.scratch) daemon.selectProject(daemon.scratch.id);
          ui.closeView();
        }}
      >
        <Icon name="circleDashed" size={15} />
        <span class="font-medium">{i18n.t("nav.scratch")}</span>
        <span class="ms-auto text-2xs text-faint">{i18n.t("nav.scratchHint")}</span>
      </button>
    {/if}

    <h2 class="eyebrow mt-4 flex h-7 items-center gap-1.5 px-2">
      {i18n.t("nav.projects")} <span class="text-dim tabular-nums">{i18n.number(daemon.activeProjects.length)}</span>
    </h2>
    <ul class="space-y-px">
      {#each daemon.activeProjects as project (project.id)}
        <ProjectRow {project} />
      {:else}
        <li class="px-2 py-1.5 text-xs text-dim">
          {daemon.isLive ? i18n.t("nav.projectsEmptyLive") : i18n.t("nav.projectsEmpty")}
        </li>
      {/each}
    </ul>

    <Collapsible.Root open={ui.completedOpen} onOpenChange={(o) => ui.setCompletedOpen(o)} class="mt-4">
      <Collapsible.Trigger class="eyebrow flex h-7 w-full items-center gap-1.5 rounded-control px-2 transition-colors hover:text-fg">
        <Icon name="chevronRight" size={12} class="transition-transform duration-200 {ui.completedOpen ? 'rotate-90' : 'rtl:-scale-x-100'}" />
        {i18n.t("nav.completed", { count: daemon.completedProjects.length })}
      </Collapsible.Trigger>
      <Collapsible.Content>
        <ul class="mt-px space-y-px">
          {#each daemon.completedProjects as project (project.id)}
            <ProjectRow {project} />
          {:else}
            <li class="px-2 py-1.5 text-xs text-dim">{i18n.t("nav.completedEmpty")}</li>
          {/each}
        </ul>
      </Collapsible.Content>
    </Collapsible.Root>
  </div>

  <div class="flex shrink-0 flex-col gap-px border-t border-line px-2 py-2" role="toolbar" aria-label={i18n.t("nav.views")}>
    {#each utilities as u (u.id)}
      <button
        type="button"
        class="nav-row"
        data-active={u.active}
        aria-pressed={u.active}
        title={u.title}
        aria-label={u.badge > 0 ? i18n.t("nav.withPending", { label: u.label, count: u.badge }) : u.label}
        onclick={u.onClick}
      >
        <Icon name={u.icon} size={15} stroke={1.75} />
        <span class="min-w-0 flex-1 truncate text-start">{u.label}</span>
        {#if u.badge > 0}
          <span class="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-accent px-1.5 text-2xs leading-none font-semibold text-on-accent tabular-nums" aria-hidden="true">{i18n.number(u.badge)}</span>
        {/if}
      </button>
    {/each}
  </div>
</nav>
