<script lang="ts">
  import { DropdownMenu } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { openAddProject } from "../../shell/new-project.svelte";
  import { requestQuit } from "../../shell/quit";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  const itemClass = "flex cursor-default items-center gap-5 rounded-control px-2 py-1.5 text-[13px] data-highlighted:bg-active data-disabled:opacity-50";
</script>

{#if windowChrome.customControls}
  <DropdownMenu.Root bind:open={ui.fileMenuOpen}>
    <DropdownMenu.Trigger class="btn btn-sm btn-ghost" data-testid="menu-file" aria-keyshortcuts={ui.shortcutLabel("openFileMenu", false).replace("Ctrl+", "Control+") || undefined}>{i18n.t("menu.file")}</DropdownMenu.Trigger>
    <DropdownMenu.Portal>
      <DropdownMenu.Content preventScroll={false} class="pop-surface z-50 min-w-44 p-1" align="start" sideOffset={4}>
        <DropdownMenu.Item data-testid="menu-file-add-project" class={itemClass} disabled={!daemon.isLive} onSelect={() => openAddProject("folder")}>{i18n.t("project.add")} <span class="kbd ms-auto">{ui.shortcutLabel("addProject", false)}</span></DropdownMenu.Item>
        <DropdownMenu.Item data-testid="menu-file-settings" class={itemClass} onSelect={() => ui.showSettings(ui.settingsSection, ui.settingsPage)}>{i18n.t("menu.settings")} <span class="kbd ms-auto">{ui.shortcutLabel("openSettings", false)}</span></DropdownMenu.Item>
        <DropdownMenu.Separator class="my-1 h-px bg-line" />
        <DropdownMenu.Item data-testid="menu-file-quit" class={itemClass} onSelect={() => void requestQuit()}>{i18n.t("menu.quit")} <span class="kbd ms-auto">{ui.shortcutLabel("quit", false)}</span></DropdownMenu.Item>
      </DropdownMenu.Content>
    </DropdownMenu.Portal>
  </DropdownMenu.Root>
{/if}
<DropdownMenu.Root>
  <DropdownMenu.Trigger class="btn btn-sm btn-ghost min-w-0 max-w-56" title={daemon.activeProject?.name} data-testid="menu-project">
    <span class="truncate">{daemon.activeProject?.name ?? i18n.t("project.none")}</span><Icon name="chevronDown" size={12}/>
  </DropdownMenu.Trigger>
  <DropdownMenu.Portal>
    <DropdownMenu.Content preventScroll={false} class="pop-surface z-50 max-h-[65vh] min-w-44 overflow-y-auto p-1" align="start" sideOffset={4}>
      {#each daemon.state.projects.filter(p => !p.scratch) as project (project.id)}
        <DropdownMenu.Item data-testid="menu-project-{project.id}" class={itemClass} onSelect={() => { daemon.selectProject(project.id); ui.closeView(); }}>
          {project.name}
          {#if project.id === daemon.state.activeProjectId}<Icon name="check" class="ms-auto" size={13}/>{/if}
        </DropdownMenu.Item>
      {/each}
      <DropdownMenu.Item data-testid="menu-project-activity" class={itemClass} disabled={!daemon.activeProject} onSelect={() => ui.openView("activity")}>{i18n.t("view.activity.title")}<Icon name="activity" class="ms-auto" size={13}/></DropdownMenu.Item>
      {#if daemon.state.projects.some(p => !p.scratch)}<DropdownMenu.Separator class="my-1 h-px bg-line" />{/if}
      <DropdownMenu.Item data-testid="menu-project-add" class={itemClass} disabled={!daemon.isLive} onSelect={() => openAddProject("folder")}>{i18n.t("project.add")}</DropdownMenu.Item>
    </DropdownMenu.Content>
  </DropdownMenu.Portal>
</DropdownMenu.Root>
