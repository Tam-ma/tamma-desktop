<script lang="ts">
  import { DropdownMenu } from "bits-ui";
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import type { SubThreadStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import StatusDot from "../primitives/StatusDot.svelte";
  import SubThreadView from "./SubThreadView.svelte";

  const tabs = $derived(daemon.activeSubThreads);
  const done = $derived(daemon.doneSubThreads);
  const all = $derived(daemon.projectSubThreads);

  // Fall back to the first active tab when the selection disappears.
  const primary = $derived(all.find((s) => s.id === ui.dockTab) ?? tabs[0] ?? null);
  const secondary = $derived(
    all.find((s) => s.id === ui.dockSplitTab && s.id !== primary?.id) ?? tabs.find((s) => s.id !== primary?.id) ?? null,
  );

  const tone: Record<SubThreadStatus, "running" | "waiting" | "error" | "done"> = {
    running: "running",
    waiting: "waiting",
    error: "error",
    done: "done",
  };
  const statusLabel: Record<SubThreadStatus, string> = {
    running: "running",
    waiting: "waiting on you",
    error: "error",
    done: "done",
  };

  function select(id: string, e?: MouseEvent): void {
    if (ui.dockSplit && e?.altKey) ui.dockSplitTab = id;
    else ui.dockTab = id;
  }
</script>

<section class="flex h-full min-h-0 flex-col bg-surface" aria-label="Sub-thread dock" data-testid="subthread-dock">
  <div class="flex h-8 shrink-0 items-center gap-1 border-b border-border px-2" role="tablist" aria-label="Active sub-threads">
    {#each tabs as sub (sub.id)}
      <button
        type="button"
        role="tab"
        aria-selected={primary?.id === sub.id}
        class="flex items-center gap-1.5 rounded px-2 py-0.5 text-xs {primary?.id === sub.id ? 'bg-raised text-fg' : 'text-muted hover:text-fg'}"
        onclick={(e) => select(sub.id, e)}
      >
        <StatusDot tone={tone[sub.status]} label={statusLabel[sub.status]} />@{sub.agent}
      </button>
    {/each}
    {#if tabs.length === 0}<span class="px-2 text-xs text-muted">No active sub-threads</span>{/if}

    <div class="ml-auto flex items-center gap-1">
      <DropdownMenu.Root>
        <DropdownMenu.Trigger class="rounded-full border border-border px-2 py-0.5 text-[11px] text-muted hover:text-fg" disabled={done.length === 0}>
          Done ({done.length}) ▾
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content class="z-50 min-w-48 rounded-md border border-border bg-surface p-1 text-xs shadow-xl" sideOffset={4}>
            {#each done as sub (sub.id)}
              <DropdownMenu.Item class="cursor-default rounded px-2 py-1 data-highlighted:bg-raised" onSelect={() => (ui.dockTab = sub.id)}>
                @{sub.agent} — {sub.title}
              </DropdownMenu.Item>
            {/each}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      <button type="button" class="dock-btn" aria-pressed={ui.dockSplit} aria-label="2-up split" title="2-up split (⌥-click a tab to fill the right side)" onclick={() => ui.toggleDockSplit()}>⫿</button>
      <button type="button" class="dock-btn" aria-pressed={ui.dockMode === "maximized"} aria-label="Maximize dock" title="Maximize" onclick={() => ui.toggleDockMaximize()}>⤢</button>
      <button type="button" class="dock-btn" aria-label="Collapse dock (⌘J)" title="Collapse ⌘J" onclick={() => ui.setDockMode("collapsed")}>⌄</button>
    </div>
  </div>

  <div class="min-h-0 flex-1">
    {#if !primary}
      <div class="flex h-full items-center justify-center text-xs text-muted">Sub-threads spawned by orc appear here.</div>
    {:else if ui.dockSplit && secondary}
      <PaneGroup direction="horizontal">
        <Pane defaultSize={50} minSize={20}><SubThreadView sub={primary} /></Pane>
        <PaneResizer />
        <Pane defaultSize={50} minSize={20}><SubThreadView sub={secondary} /></Pane>
      </PaneGroup>
    {:else}
      <SubThreadView sub={primary} />
    {/if}
  </div>
</section>

<style>
  .dock-btn {
    border-radius: 0.25rem;
    padding: 0 0.375rem;
    color: var(--color-muted);
  }
  .dock-btn:hover,
  .dock-btn[aria-pressed="true"] {
    color: var(--color-fg);
    background: var(--color-raised);
  }
</style>
