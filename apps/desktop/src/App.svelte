<!--
  Locked 4-zone focus-first layout (DESKTOP-UI-UX-DESIGN §2):
  Left Nav (⌘B, 0 px when hidden) · Center orc canvas (+ bottom dock ⌘J) ·
  Right pane (⌘⇧B). Zen (⌘\) hides left + right + bottom together.

  The sidebar runs the full window height; the title bar (the window's only
  top row — the OS title bar is off) spans the centre and right zones, so the
  window buttons always sit in the window's top corner
  (DESKTOP-VISUAL-SYSTEM §6).
-->
<script lang="ts">
  import { isTauri } from "@tauri-apps/api/core";
  import { usage } from "./lib/stores/usage.svelte";
  import { updates } from "./lib/stores/updates.svelte";
  import { onMount, untrack } from "svelte";
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import { openExternal } from "./lib/shell/open-external";
  import { wireEffects } from "./lib/app-effects";
  import { onWindowFocus } from "./lib/components/settings/providers/toolRefresh";
  import CenterCanvas from "./lib/components/canvas/CenterCanvas.svelte";
  import LeftNav from "./lib/components/nav/LeftNav.svelte";
  import RightPane from "./lib/components/right/RightPane.svelte";
  import Icon from "./lib/components/primitives/Icon.svelte";
  import CommandPalette from "./lib/components/shell/CommandPalette.svelte";
  import NewWorkflowConfirm from "./lib/components/shell/NewWorkflowConfirm.svelte";
  import AddProjectDialog from "./lib/components/shell/AddProjectDialog.svelte";
  import QuitDialog from "./lib/components/shell/QuitDialog.svelte";
  import RolesPrompt from "./lib/components/settings/RolesPrompt.svelte";
  import { rolesPrompt } from "./lib/stores/rolesPrompt.svelte";
  import { tutorial } from "./lib/stores/tutorial.svelte";
  import TitleBar from "./lib/components/shell/TitleBar.svelte";
  import LiveRegion from "./lib/components/a11y/LiveRegion.svelte";
  import ActionHistoryDrawer from "./lib/components/status/ActionHistoryDrawer.svelte";
  import StatusBar from "./lib/components/status/StatusBar.svelte";
  import UsageMiniWidget from "./lib/components/usage/UsageMiniWidget.svelte";
  import CustomLevelsNotice from "./lib/components/status/CustomLevelsNotice.svelte";
  import UndoChip from "./lib/components/status/UndoChip.svelte";
  import { i18n } from "./lib/i18n/i18n.svelte";
  import { loadProgress } from "./lib/welcome/discovery";
  import { selectTransport } from "./lib/ipc/select";
  import type { Transport } from "./lib/ipc/transport";
  import { isMacPlatform } from "./lib/keybindings";
  import { daemon } from "./lib/stores/daemon.svelte";
  import { approvalRecords } from "./lib/stores/approval-records.svelte";
  import { tammaAi } from "./lib/brain/brain.svelte";
  import { requirements } from "./lib/requirements/requirements.svelte";
  import { devruns } from "./lib/devruns/devruns.svelte";
  import { LOCKED_SIZES, ui } from "./lib/stores/ui.svelte";
  import { nativeWindowController, windowChrome, type WindowController } from "./lib/shell/window-chrome.svelte";

  // `firstRun` is passed only by the real entry point (main.ts): the welcome
  // flow opens until it has been finished or skipped once (D6-1 AC1).
  // `chrome` lets tests and the screenshot harness stand in for the native window.
  let { transport = undefined, firstRun = false, chrome = undefined }: { transport?: Transport; firstRun?: boolean; chrome?: WindowController } = $props();

  let innerWidth = $state(1440);
  let innerHeight = $state(900);
  let usageWidgetPinned = $state(
    (() => {
      try {
        return typeof localStorage !== "undefined" && localStorage.getItem("tamma.usageWidgetPinned") === "1";
      } catch {
        return false;
      }
    })(),
  );
  function setUsageWidgetPinned(next: boolean): void {
    usageWidgetPinned = next;
    try {
      if (typeof localStorage !== "undefined") {
        if (next) localStorage.setItem("tamma.usageWidgetPinned", "1");
        else localStorage.removeItem("tamma.usageWidgetPinned");
      }
    } catch {
      // Ignore restricted storage.
    }
  }
  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);

  // Locked px defaults expressed as percentages of the current window.
  const pct = (px: number) => Math.min(45, Math.max(8, (px / Math.max(innerWidth, 1)) * 100));
  const leftPct = $derived(pct(LOCKED_SIZES.leftPx));
  // The centre and right zones share the width left over by the sidebar.
  const mainWidth = $derived(Math.max(innerWidth - (ui.showLeft ? LOCKED_SIZES.leftPx : 0), 1));
  const rightPct = $derived(Math.min(45, Math.max(8, (LOCKED_SIZES.rightPx / mainWidth) * 100)));
  const centerMinPct = $derived(Math.min(80, (LOCKED_SIZES.centerMinPx / mainWidth) * 100));
  const mainMinPct = $derived(Math.min(80, (LOCKED_SIZES.centerMinPx / Math.max(innerWidth, 1)) * 100));

  $effect(() => {
    if (daemon.isLive) return daemon.watchApprovals();
  });

  // #590: answered approvals the store has not taken yet (health check on connect, then polled).
  $effect(() => {
    if (daemon.isLive) return untrack(() => approvalRecords.watch(() => daemon.request("daemon_call", { op: { op: "daemon_health_check" } })));
  });

  // Questions and approvals paused Tamma AI runs wait on (local reads; shown in Settings).
  $effect(() => {
    if (daemon.isLive) return untrack(() => tammaAi.watchWaits());
  });

  // Requirements runs survive a restart in tammad: on connecting, pick every open run up where
  // it stopped (tammad reconciles with Tamma AI) so the sidebar lists them.
  // A restart of tammad (a new pid or store) is a new instance: resume again.
  const daemonInstance = $derived.by(() => {
    if (daemon.connection.phase !== "connected") return "";
    const live = daemon.state.live;
    if (live && live.state !== "connected") return "";
    return `${live?.daemon?.storeId ?? "local"}:${live?.daemon?.pid ?? ""}`;
  });
  $effect(() => {
    const instance = daemonInstance;
    if (instance) untrack(() => void requirements.connected(instance));
    // Debug and coding runs too: each picks up at the step it was at.
    if (instance) untrack(() => void devruns.connected(instance));
  });

  // After an upgrade set up new kinds of work from the person's choices, say so once.
  $effect(() => {
    if (daemon.isLive) untrack(() => void rolesPrompt.announceSetup());
  });

  $effect(() => {
    if (daemon.isLive && daemon.state.lifecycle === "ready") return untrack(() => usage.startChecks());
  });

  // Nothing runs by itself until the automation tutorial is finished. On connecting, read
  // whether it is, and open it once if it is not and nothing else is open.
  $effect(() => {
    const instance = daemonInstance;
    if (instance) untrack(() => void tutorial.refresh().then(() => tutorial.autoOpen()));
  });

  // The macOS traffic lights are native; name them in the UI's language (#240).
  $effect(() => {
    const labels = { close: i18n.t("window.close"), minimize: i18n.t("window.minimize"), zoom: i18n.t("window.zoom") };
    if (windowChrome.platform === "macos") untrack(() => void windowChrome.labelNativeButtons(labels));
  });

  onMount(() => {
    const offEffects = wireEffects(daemon, ui);
    const offChrome = windowChrome.attach(chrome ?? nativeWindowController());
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
    const offUpdates = isTauri()
      ? updates.startAutoCheck((release) => {
          if (ui.notice) return false;
          ui.notice = {
            level: "info",
            message: i18n.t("updates.notice", { version: release.version }),
            action: {
              label: i18n.t("updates.notice.action"),
              run: () => ui.showSettings("updates"),
            },
          };
          return true;
        })
      : () => {};
    // A tool installed while Tamma was in the background is found when it comes back.
    const onFocus = () => onWindowFocus();
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      offUpdates();
      offEffects();
      offChrome();
      daemon.stop();
    };
  });

  function onLinkClick(event: MouseEvent): void {
    if (event.type === "auxclick" && event.button !== 1) return;
    if (event.defaultPrevented || !(event.target instanceof Element)) return;
    const anchor = event.target.closest("a[href]");
    if (!(anchor instanceof HTMLAnchorElement)) return;
    if (anchor.target !== "_blank" && anchor.origin === location.origin) return;
    event.preventDefault();
    void openExternal(anchor.href).catch(() => {
      ui.notice = { level: "error", message: i18n.t("external.failed") };
    });
  }

  function onKeydown(e: KeyboardEvent): void {
    if (e.defaultPrevented) return;
    const action = ui.keys.resolve(e, isMac);
    if (!action) return;
    if (action === "openFileMenu" && (!windowChrome.customControls ||
        document.querySelector(':is([role="dialog"], [role="alertdialog"]):not([hidden]):not([data-state="closed"])'))) return;
    e.preventDefault();
    if (e.repeat && ["addProject", "openSettings", "quit", "openFileMenu"].includes(action)) return;
    ui.dispatch(action);
  }
</script>

<svelte:window onclick={onLinkClick} onauxclick={onLinkClick} bind:innerWidth bind:innerHeight onkeydown={onKeydown} />

<div class="flex h-full flex-col" data-testid="app-shell" data-zen={ui.zen} data-platform={windowChrome.platform}>
  <div class="min-h-0 flex-1">
    <PaneGroup direction="horizontal">
      {#if ui.showLeft}
        <Pane id="zone-left" order={1} defaultSize={leftPct} minSize={10} maxSize={35}>
          <div class="h-full" data-focus-region="left" aria-label="Left navigation" role="region" tabindex="-1"><LeftNav /></div>
        </Pane>
        <PaneResizer aria-label={i18n.t("pane.resize.left")} data-testid="resize-left" />
      {/if}
      <Pane id="zone-main" order={2} minSize={mainMinPct}>
        <div class="flex h-full min-h-0 min-w-0 flex-col">
          <TitleBar />
          {#if daemon.needsDesktopRestart}
            <div
              class="flex flex-wrap items-center gap-2 border-b border-warn/40 bg-warn/10 px-3 py-2 text-xs text-fg"
              role="alert"
              data-testid="cli-daemon-banner"
            >
              <Icon name="alert" size={14} class="shrink-0 text-warn" />
              <span class="min-w-0 flex-1">
                Tamma was started from the command line, so settings can't be changed here. Restart Tamma to manage settings.
              </span>
              {#if daemon.restartConfirmCount !== null}
                <span class="text-warn" data-testid="restart-tamma-warning">
                  {daemon.restartConfirmCount > 0
                    ? `${daemon.restartConfirmCount} active ${daemon.restartConfirmCount === 1 ? "task is" : "tasks are"} running.`
                    : "Work may still be running."}
                </span>
                <button
                  type="button"
                  class="btn btn-sm btn-danger"
                  disabled={daemon.restartingDaemon}
                  data-testid="restart-tamma-confirm"
                  onclick={() => void daemon.restartOwnedDaemon(true)}
                >
                  {daemon.restartingDaemon ? "Restarting…" : "Restart anyway"}
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost"
                  disabled={daemon.restartingDaemon}
                  data-testid="restart-tamma-cancel"
                  onclick={() => daemon.cancelRestartPrompt()}
                >
                  Cancel
                </button>
              {:else}
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={daemon.restartingDaemon}
                  data-testid="restart-tamma-btn"
                  onclick={() => void daemon.restartOwnedDaemon(false)}
                >
                  {daemon.restartingDaemon ? "Restarting…" : "Restart Tamma"}
                </button>
              {/if}
              {#if daemon.restartError}
                <span class="w-full text-danger" data-testid="restart-tamma-error">{daemon.restartError}</span>
              {/if}
            </div>
          {/if}
          {#if tutorial.paused && ui.view !== "tutorial"}
            <div class="flex flex-wrap items-center gap-2 border-b border-warn/40 bg-warn/10 px-3 py-2 text-xs text-fg" role="status" data-testid="tutorial-banner">
              <Icon name="shield" size={14} class="shrink-0 text-warn" />
              <span class="min-w-0 flex-1">{i18n.t(tutorial.status?.needsUpdate ? "tutorial.banner.update" : "tutorial.banner.paused")}</span>
              <button type="button" class="btn btn-sm btn-primary" data-testid="tutorial-banner-open" onclick={() => tutorial.open()}>
                {i18n.t(tutorial.status?.needsUpdate ? "tutorial.banner.update.action" : tutorial.index > 0 ? "tutorial.banner.continue" : "tutorial.banner.start")}
              </button>
            </div>
          {/if}
          <div class="min-h-0 flex-1">
            <PaneGroup direction="horizontal">
              <Pane id="zone-center" order={1} minSize={centerMinPct}>
                <CenterCanvas heightPx={innerHeight} />
              </Pane>
              {#if ui.showRight}
                <PaneResizer aria-label={i18n.t("pane.resize.right")} data-testid="resize-right" />
                <Pane id="zone-right" order={2} defaultSize={rightPct} minSize={15} maxSize={55}>
                  <div class="h-full" data-focus-region="right" aria-label="Right inspector" role="region" tabindex="-1"><RightPane /></div>
                </Pane>
              {/if}
            </PaneGroup>
          </div>
        </div>
      </Pane>
    </PaneGroup>
  </div>

  <CustomLevelsNotice />

  {#if ui.policyToast || ui.notice}
    <div
      class="flex shrink-0 flex-col gap-1.5 border-t border-line bg-chrome px-3 py-1.5"
      data-testid="toast-stack"
    >
      {#if ui.policyToast}
        {@const toast = ui.policyToast}
        <div
          class="pop-surface flex items-start gap-2 px-3 py-2 text-xs"
          role="status"
          data-testid="policy-toast"
        >
          <Icon name="sliders" size={14} class="mt-px shrink-0 text-faint" />
          <div class="min-w-0 flex-1">
            <p class="font-medium">{i18n.t("policy.toastTitle", { old: toast.change.old ?? "—", new: toast.change.new, surface: toast.change.surface })}</p>
            <p class="mt-0.5 text-muted">{i18n.t("policy.toastBody", { list: toast.workflows.join(", ") })}</p>
          </div>
          <button
            type="button"
            class="-m-1 flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-surface-2"
            aria-label={i18n.t("common.dismiss")}
            onclick={() => (ui.policyToast = null)}
            data-testid="policy-toast-dismiss"
          ><Icon name="x" size={13} /></button>
        </div>
      {/if}
      {#if ui.notice}
        <div
          class="pop-surface flex items-start gap-2 px-3 py-2 text-xs {ui.notice.level === 'error' ? 'text-danger' : ''}"
          role={ui.notice.level === "error" ? "alert" : "status"}
          data-testid="notice-toast"
        >
          <span class="min-w-0 flex-1">{ui.notice.message}</span>
          {#if ui.notice.action}
            {@const action = ui.notice.action}
            <button type="button" class="shrink-0 font-medium text-accent underline underline-offset-2" data-testid="notice-action" onclick={() => { const run = action.run; ui.notice = null; run(); }}>{action.label}</button>
          {/if}
          <button type="button" class="icon-btn -m-1 !size-6 shrink-0" aria-label={i18n.t("common.dismiss")} onclick={() => (ui.notice = null)} data-testid="notice-toast-dismiss"><Icon name="x" size={14} /></button>
        </div>
      {/if}
    </div>
  {/if}

  <StatusBar bind:usageWidgetPinned onUsageWidgetPinChange={setUsageWidgetPinned} />
</div>

{#if usageWidgetPinned}
  <UsageMiniWidget onClose={() => setUsageWidgetPinned(false)} />
{/if}

<LiveRegion />
<UndoChip />
<ActionHistoryDrawer />
<CommandPalette />
<QuitDialog />
<RolesPrompt />
<NewWorkflowConfirm />
<AddProjectDialog />
