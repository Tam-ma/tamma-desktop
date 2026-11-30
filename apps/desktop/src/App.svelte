<!--
  Locked 4-zone focus-first layout (DESKTOP-UI-UX-DESIGN §2):
  Left Nav (⌘B, 0 px when hidden) · Center orc canvas (+ bottom dock ⌘J) ·
  Right pane (⌘⇧B). Zen (⌘\) hides left + right + bottom together.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import { wireEffects } from "./lib/app-effects";
  import CenterCanvas from "./lib/components/canvas/CenterCanvas.svelte";
  import LeftNav from "./lib/components/nav/LeftNav.svelte";
  import RightPane from "./lib/components/right/RightPane.svelte";
  import Icon from "./lib/components/primitives/Icon.svelte";
  import CommandPalette from "./lib/components/shell/CommandPalette.svelte";
  import NewWorkflowConfirm from "./lib/components/shell/NewWorkflowConfirm.svelte";
  import QuitDialog from "./lib/components/shell/QuitDialog.svelte";
  import LiveRegion from "./lib/components/a11y/LiveRegion.svelte";
  import ActionHistoryDrawer from "./lib/components/status/ActionHistoryDrawer.svelte";
  import StatusBar from "./lib/components/status/StatusBar.svelte";
  import UndoChip from "./lib/components/status/UndoChip.svelte";
  import { i18n } from "./lib/i18n/i18n.svelte";
  import { loadProgress } from "./lib/welcome/discovery";
  import { selectTransport } from "./lib/ipc/select";
  import type { Transport } from "./lib/ipc/transport";
  import { isMacPlatform } from "./lib/keybindings";
  import { daemon } from "./lib/stores/daemon.svelte";
  import { LOCKED_SIZES, ui } from "./lib/stores/ui.svelte";

  // `firstRun` is passed only by the real entry point (main.ts): the welcome
  // flow opens until it has been finished or skipped once (D6-1 AC1).
  let { transport = undefined, firstRun = false }: { transport?: Transport; firstRun?: boolean } = $props();

  let innerWidth = $state(1440);
  let innerHeight = $state(900);
  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);

  // Locked px defaults expressed as percentages of the current window.
  const pct = (px: number) => Math.min(45, Math.max(8, (px / Math.max(innerWidth, 1)) * 100));
  const leftPct = $derived(pct(LOCKED_SIZES.leftPx));
  const rightPct = $derived(pct(LOCKED_SIZES.rightPx));
  const centerMinPct = $derived(Math.min(80, (LOCKED_SIZES.centerMinPx / Math.max(innerWidth, 1)) * 100));

  $effect(() => {
    if (daemon.isLive) return daemon.watchApprovals();
  });

  onMount(() => {
    const offEffects = wireEffects(daemon, ui);
    i18n.apply();
    if (firstRun) {
      let storage: Storage | null = null;
      try {
        storage = typeof localStorage === "undefined" ? null : localStorage;
      } catch {
        storage = null;
      }
      if (!loadProgress(storage).finished) ui.openView("welcome");
    }
    void daemon.start(transport ?? selectTransport());
    return () => {
      offEffects();
      daemon.stop();
    };
  });

  import { requestQuit } from "./lib/shell/quit";

  function onKeydown(e: KeyboardEvent): void {
    if (e.defaultPrevented) return;
    if ((isMac ? e.metaKey : e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "q") {
      e.preventDefault();
      if (!e.repeat) void requestQuit();
      return;
    }
    const action = ui.keys.resolve(e, isMac);
    if (!action) return;
    e.preventDefault();
    ui.dispatch(action);
  }
</script>

<svelte:window bind:innerWidth bind:innerHeight onkeydown={onKeydown} />

<div class="flex h-full flex-col" data-testid="app-shell" data-zen={ui.zen}>
  <div class="min-h-0 flex-1">
    <PaneGroup direction="horizontal">
      {#if ui.showLeft}
        <Pane id="zone-left" order={1} defaultSize={leftPct} minSize={10} maxSize={35}>
          <div class="h-full" data-focus-region="left" aria-label="Left navigation" role="region" tabindex="-1"><LeftNav /></div>
        </Pane>
        <PaneResizer />
      {/if}
      <Pane id="zone-center" order={2} minSize={centerMinPct}>
        <CenterCanvas heightPx={innerHeight} />
      </Pane>
      {#if ui.showRight}
        <PaneResizer />
        <Pane id="zone-right" order={3} defaultSize={rightPct} minSize={15} maxSize={55}>
          <div class="h-full" data-focus-region="right" aria-label="Right inspector" role="region" tabindex="-1"><RightPane /></div>
        </Pane>
      {/if}
    </PaneGroup>
  </div>

  <StatusBar />

  {#if ui.notice}
    <div
      class="fixed end-4 bottom-10 z-50 flex max-w-sm items-start gap-2 rounded-lg border px-3 py-2.5 text-xs shadow-xl {ui.notice.level === 'error' ? 'border-danger/50 bg-surface text-danger' : 'border-border bg-surface'}"
      role={ui.notice.level === "error" ? "alert" : "status"}
    >
      <span class="flex-1">{ui.notice.message}</span>
      <button type="button" class="-m-1 flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-surface-2 hover:text-fg" aria-label="Dismiss" onclick={() => (ui.notice = null)}><Icon name="x" size={14} /></button>
    </div>
  {/if}
</div>

<LiveRegion />
<UndoChip />
<ActionHistoryDrawer />
<CommandPalette />
<QuitDialog />
<NewWorkflowConfirm />
