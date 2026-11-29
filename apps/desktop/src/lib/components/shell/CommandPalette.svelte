<script lang="ts">
  import { Command, Dialog } from "bits-ui";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  interface PaletteItem {
    id: string;
    group: string;
    label: string;
    hint?: string;
    run: () => void;
  }

  const items = $derived.by((): PaletteItem[] => {
    const out: PaletteItem[] = [
      { id: "left", group: "Layout", label: "Toggle left navigation", hint: SHORTCUT_LABELS.toggleLeft, run: () => ui.toggleLeft() },
      { id: "dock", group: "Layout", label: "Toggle sub-thread dock", hint: SHORTCUT_LABELS.toggleDock, run: () => ui.toggleDock() },
      { id: "right", group: "Layout", label: "Toggle right pane", hint: SHORTCUT_LABELS.toggleRight, run: () => ui.toggleRight() },
      { id: "zen", group: "Layout", label: "Zen focus", hint: SHORTCUT_LABELS.toggleZen, run: () => ui.toggleZen() },
      { id: "lawh", group: "Panes", label: "Open Lawh decisions", run: () => ui.openRight("lawh") },
      { id: "browser", group: "Panes", label: "Open browser preview", run: () => ui.openRight("browser") },
      { id: "sim", group: "Panes", label: "Open simulator", run: () => ui.openRight("simulator") },
      { id: "diff", group: "Panes", label: "Open diff / PR", run: () => ui.openRight("diff") },
      { id: "config", group: "Views", label: "Config Studio", run: () => ui.openView("config") },
      { id: "providers", group: "Views", label: "Usage & Limits", hint: SHORTCUT_LABELS.openUsage, run: () => ui.openUsage("usage") },
      { id: "limits", group: "Views", label: "Usage & Limits · Limits tab", run: () => ui.openUsage("limits") },
      { id: "dock-terminal", group: "Panes", label: "Open terminal in the dock", run: () => { ui.setDockPanel("terminal"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "dock-tree", group: "Panes", label: "Open thread tree in the dock", run: () => { ui.setDockPanel("tree"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "theme", group: "App", label: "Toggle light / dark theme", run: () => ui.toggleTheme() },
      { id: "tasks", group: "Views", label: "Tasks board", run: () => ui.openView("tasks") },
      { id: "inbox", group: "Views", label: "Reading Room inbox", run: () => ui.openView("inbox") },
      { id: "orc", group: "Views", label: "Back to orc thread", run: () => ui.closeView() },
      { id: "stop", group: "App", label: "Stop Tamma daemon…", run: () => (ui.stopDaemonOpen = true) },
      { id: "quit", group: "App", label: "Quit TammaDesktop UI (daemon keeps running)", run: () => void daemon.request("quit_ui", {}).catch((e: unknown) => (ui.notice = { level: "error", message: e instanceof Error ? e.message : String(e) })) },
    ];
    for (const item of daemon.activeThread) {
      if (item.kind === "divider") {
        out.push({ id: `task-${item.id}`, group: "Jump to task", label: item.label, run: () => (ui.jumpTarget = item.id) });
      }
    }
    for (const p of daemon.state.projects) {
      out.push({ id: `proj-${p.id}`, group: "Switch project", label: p.name, run: () => daemon.selectProject(p.id) });
    }
    return out;
  });

  const groups = $derived([...new Set(items.map((i) => i.group))]);

  function run(item: PaletteItem): void {
    ui.paletteOpen = false;
    item.run();
  }
</script>

<Dialog.Root bind:open={ui.paletteOpen}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-black/40" />
    <Dialog.Content class="fixed top-[15%] left-1/2 z-50 w-[560px] max-w-[90vw] -translate-x-1/2 overflow-hidden rounded-lg border border-border bg-surface shadow-2xl">
      <Dialog.Title class="sr-only">Command palette</Dialog.Title>
      <Command.Root class="flex flex-col" label="Command palette">
        <Command.Input class="h-11 border-b border-border bg-transparent px-4 text-sm outline-none placeholder:text-muted" placeholder="Type a command, task or project…" />
        <Command.List class="max-h-80 overflow-y-auto p-1">
          <Command.Viewport>
            <Command.Empty class="px-3 py-6 text-center text-xs text-muted">No matches.</Command.Empty>
            {#each groups as group (group)}
              <Command.Group>
                <Command.GroupHeading class="px-3 pt-2 pb-1 text-[10px] font-semibold tracking-wider text-muted uppercase">{group}</Command.GroupHeading>
                <Command.GroupItems>
                  {#each items.filter((i) => i.group === group) as item (item.id)}
                    <Command.Item value={`${group} ${item.label}`} onSelect={() => run(item)} class="flex cursor-default items-center rounded px-3 py-1.5 text-sm data-selected:bg-raised">
                      <span>{item.label}</span>
                      {#if item.hint}<span class="ml-auto font-mono text-[11px] text-muted">{item.hint}</span>{/if}
                    </Command.Item>
                  {/each}
                </Command.GroupItems>
              </Command.Group>
            {/each}
          </Command.Viewport>
        </Command.List>
      </Command.Root>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
