<script lang="ts">
  import { DropdownMenu } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { addProjectFromWindow } from "../../shell/add-project";
  import { requestQuit } from "../../shell/quit";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let fileOpen = $state(false);
  let fileTrigger = $state<HTMLButtonElement | null>(null);
  const itemClass = "flex cursor-default items-center gap-5 rounded-control px-2 py-1.5 text-[13px] data-highlighted:bg-active data-disabled:opacity-50";
  function onKeydown(e: KeyboardEvent) {
    if (fileTrigger && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      fileTrigger.focus();
      fileOpen = true;
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />
{#if windowChrome.customControls}
  <DropdownMenu.Root bind:open={fileOpen}>
    <DropdownMenu.Trigger bind:ref={fileTrigger} class="btn btn-sm btn-ghost" aria-keyshortcuts="Alt+F">{i18n.t("menu.file")}</DropdownMenu.Trigger>
    <DropdownMenu.Portal>
      <DropdownMenu.Content class="pop-surface z-50 min-w-44 p-1" align="start" sideOffset={4}>
        <DropdownMenu.Item class={itemClass} disabled={!daemon.isLive} onSelect={() => void addProjectFromWindow()}>{i18n.t("project.add")} <span class="kbd ms-auto">Ctrl+O</span></DropdownMenu.Item>
        <DropdownMenu.Item class={itemClass} onSelect={() => ui.showSettings(ui.settingsSection, ui.settingsPage)}>{i18n.t("menu.settings")} <span class="kbd ms-auto">Ctrl+,</span></DropdownMenu.Item>
        <DropdownMenu.Separator class="my-1 h-px bg-line" />
        <DropdownMenu.Item class={itemClass} onSelect={() => void requestQuit()}>{i18n.t("menu.quit")} <span class="kbd ms-auto">Ctrl+Q</span></DropdownMenu.Item>
      </DropdownMenu.Content>
    </DropdownMenu.Portal>
  </DropdownMenu.Root>
{/if}
<DropdownMenu.Root>
  <DropdownMenu.Trigger class="btn btn-sm btn-ghost min-w-0 max-w-56" title={daemon.activeProject?.name}>
    <span class="truncate">{daemon.activeProject?.name ?? i18n.t("project.none")}</span><Icon name="chevronDown" size={12}/>
  </DropdownMenu.Trigger>
  <DropdownMenu.Portal>
    <DropdownMenu.Content class="pop-surface z-50 max-h-[65vh] min-w-44 overflow-y-auto p-1" align="start" sideOffset={4}>
      {#each daemon.state.projects.filter(p => !p.scratch) as project (project.id)}
        <DropdownMenu.Item class={itemClass} onSelect={() => { daemon.selectProject(project.id); ui.closeView(); }}>
          {project.name}
          {#if project.id === daemon.state.activeProjectId}<Icon name="check" class="ms-auto" size={13}/>{/if}
        </DropdownMenu.Item>
      {/each}
      {#if daemon.state.projects.some(p => !p.scratch)}<DropdownMenu.Separator class="my-1 h-px bg-line" />{/if}
      <DropdownMenu.Item class={itemClass} disabled={!daemon.isLive} onSelect={() => void addProjectFromWindow()}>{i18n.t("project.add")}</DropdownMenu.Item>
    </DropdownMenu.Content>
  </DropdownMenu.Portal>
</DropdownMenu.Root>
