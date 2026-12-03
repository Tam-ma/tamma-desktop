<script lang="ts">
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import { i18n } from "../../i18n/i18n.svelte";
  import { LOCKED_SIZES, ui } from "../../stores/ui.svelte";
  import DockStrip from "../dock/DockStrip.svelte";
  import SubThreadDock from "../dock/SubThreadDock.svelte";
  import GlobalView from "../views/GlobalView.svelte";
  import OrcThread from "./OrcThread.svelte";

  let { heightPx = 800 }: { heightPx?: number } = $props();
  // Locked 210 px dock default, expressed as a share of the canvas height.
  const dockPct = $derived(Math.min(60, Math.max(15, (LOCKED_SIZES.dockPx / Math.max(heightPx, 1)) * 100)));
  // Settings takes the whole centre zone (visual system §5.5). The saved dock
  // state is untouched, so the panel is back exactly as it was on "Back to chat".
  const showDock = $derived(ui.showDock && !ui.settingsOpen);
  const showDockStrip = $derived(ui.showDockStrip && !ui.settingsOpen);
</script>

<section class="flex h-full min-h-0 min-w-0 flex-col bg-bg" aria-label="Conversation" data-focus-region="main" tabindex="-1" data-testid="center-canvas">
  <div class="min-h-0 flex-1">
    {#if ui.dockMode === "maximized" && showDock}
      <SubThreadDock />
    {:else}
      <PaneGroup direction="vertical">
        <Pane order={1} minSize={30}>
          {#if ui.view === "orc"}<OrcThread />{:else}<GlobalView />{/if}
        </Pane>
        {#if showDock}
          <PaneResizer aria-label={i18n.t("pane.resize.dock")} data-testid="resize-dock" />
          <Pane order={2} defaultSize={dockPct} minSize={12} maxSize={75}>
            <SubThreadDock />
          </Pane>
        {/if}
      </PaneGroup>
    {/if}
  </div>
  {#if showDockStrip}<DockStrip />{/if}
</section>
