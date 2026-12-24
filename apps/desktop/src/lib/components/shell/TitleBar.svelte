<!--
  The window's single top row (visual system §6): thread title, panel toggles
  and, on Windows / Linux, the window buttons. It is the title bar — the OS one
  is off — so the row is a drag region; interactive children are not.

  It spans the conversation and the side panel. The sidebar draws its own
  header in the same row; when the sidebar is hidden this bar takes over the
  "show sidebar" button and, on macOS, the inset that clears the traffic lights.
-->
<script lang="ts">
  import { selectTransport } from "../../ipc/select";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { attachCommand, isHandoffId } from "../../shell/handoff";
  import { openInTerminal } from "../../shell/actions";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import QuotaPill from "../canvas/QuotaPill.svelte";
  import Icon from "../primitives/Icon.svelte";
  import WindowControls from "./WindowControls.svelte";

  const project = $derived(daemon.activeProject);
  const checksTone = $derived(
    project?.pr?.checks === "passing" ? "text-ok" : project?.pr?.checks === "failing" ? "text-danger" : "text-warn",
  );
  const checksGlyph = $derived<"check" | "x" | "circleDashed">(
    project?.pr?.checks === "passing" ? "check" : project?.pr?.checks === "failing" ? "x" : "circleDashed",
  );
  const live = $derived(daemon.state.live);
  /** The handoff cursor: whatever this surface has rendered for the workflow. */
  const cursor = $derived(ui.handoff?.workflowId === project?.id ? (ui.handoff?.cursor ?? undefined) : undefined);
  const attachTitle = $derived(project && isHandoffId(project.id) ? i18n.t("handoff.copyTitle", { command: i18n.ltr(attachCommand(project.id, cursor)) }) : "");
  let reconnecting = $state(false);
  // The traffic lights are always at the window's physical top-left. Left-to-right
  // that is the sidebar header (or this bar's start when the sidebar is hidden);
  // right-to-left the sidebar moves to the right, so it is this bar's end.
  const insetAtStart = $derived(windowChrome.trafficLights && i18n.dir === "ltr" && !ui.showLeft);
  const insetAtEnd = $derived(windowChrome.trafficLights && i18n.dir === "rtl");
  // Windows and Linux buttons stay in the physical top-right corner. Right-to-left
  // that corner is the sidebar header, or this bar's start when the sidebar is hidden.
  const controlsAtStart = $derived(windowChrome.customControls && i18n.dir === "rtl" && !ui.showLeft);

  async function reconnect(): Promise<void> {
    reconnecting = true;
    try {
      await daemon.reconnect(selectTransport());
    } finally {
      reconnecting = false;
    }
  }
</script>

<header
  class="@container flex min-w-0 shrink-0 items-center gap-2 overflow-hidden bg-bg ps-3 {windowChrome.customControls ? '' : 'pe-2'}"
  style:height="var(--titlebar-height)"
  aria-label={i18n.t("titlebar.label")}
  data-testid="title-bar"
  data-platform={windowChrome.platform}
  data-tauri-drag-region
>
  {#if insetAtStart}
    <span class="-ms-3 shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
  {/if}
  {#if controlsAtStart}
    <span class="-ms-3 shrink-0 self-stretch" style:width="var(--window-controls-inset)" data-testid="window-controls-inset" data-tauri-drag-region></span>
  {/if}
  {#if !ui.showLeft}
    <button type="button" class="icon-btn" aria-pressed={ui.showLeft} aria-label={i18n.t("titlebar.sidebar", { keys: SHORTCUT_LABELS.toggleLeft })} title={i18n.t("titlebar.showSidebar", { keys: i18n.ltr(SHORTCUT_LABELS.toggleLeft) })} onclick={() => ui.toggleLeft()}><Icon name="sbLeft" size={17} filled={ui.showLeft} class="rtl:-scale-x-100" /></button>
  {/if}

  <!-- "deep": the title, branch and icons all drag the window; the Reconnect button still clicks. -->
  <div class="flex min-w-0 items-center gap-2.5 overflow-hidden" data-tauri-drag-region="deep">
    <span class="max-w-56 shrink-0 truncate text-[13px] font-semibold" title={project?.name} dir="auto" data-tauri-drag-region>{project?.name ?? i18n.t("titlebar.noProject")}</span>
    {#if project?.branch}
      <span class="flex shrink-0 items-center gap-1.5 whitespace-nowrap font-mono text-xs text-faint" data-testid="branch-pill" title={project.branch} data-tauri-drag-region>
        <Icon name="branch" size={13} class="shrink-0" />
        <span class="hidden max-w-40 truncate @[60rem]:inline" dir="ltr" data-tauri-drag-region>{project.branch}</span>
        {#if project.pr}
          <span class="flex shrink-0 items-center gap-1 font-sans text-muted" data-tauri-drag-region>
            <span class="text-dim" aria-hidden="true">·</span>
            {i18n.t("pr.number", { number: String(project.pr.number) })}
            <span class={checksTone} role="img" aria-label={i18n.t("pr.checks", { state: i18n.t(`pr.checks.${project.pr.checks}`) })}><Icon name={checksGlyph} size={13} stroke={2.25} /></span>
          </span>
        {/if}
      </span>
    {/if}
    {#if live && live.state !== "connected"}
      <span
        class="flex shrink-0 items-center gap-1.5 whitespace-nowrap text-xs font-medium {live.state === 'draining' ? 'text-warn' : 'text-danger'}"
        title={daemon.connection.note}
        data-testid="live-badge"
        data-tauri-drag-region
      >
        <span class="size-1.5 rounded-full bg-current"></span>
        {live.state === "draining" ? i18n.t("connection.draining") : i18n.t("connection.offline")}
      </span>
      {#if live.state === "disconnected"}
        <button type="button" class="btn btn-sm shrink-0" disabled={reconnecting} onclick={() => void reconnect()}>
          <Icon name="refresh" size={13} />{i18n.t("connection.reconnect")}
        </button>
      {/if}
    {/if}
  </div>

  <span class="min-w-4 flex-1 self-stretch" data-tauri-drag-region></span>

  <div class="flex shrink-0 items-center gap-1">
    {#if project && isHandoffId(project.id)}
      <button type="button" class="btn btn-sm btn-ghost shrink-0" data-testid="open-in-terminal" title={attachTitle} onclick={() => void openInTerminal(project.id, cursor)}>
        <Icon name="terminal" size={13} /><span class="hidden @[58rem]:inline">{i18n.t("handoff.open")}</span>
      </button>
    {/if}
    <QuotaPill />
    <div class="flex shrink-0 items-center gap-0.5" role="group" aria-label={i18n.t("titlebar.panels")}>
      <button type="button" class="icon-btn" aria-pressed={ui.showDock && !ui.settingsOpen} aria-label={i18n.t("titlebar.dock", { keys: SHORTCUT_LABELS.toggleDock })} title={ui.settingsOpen ? i18n.t("titlebar.dockHidden") : i18n.t("titlebar.dockTitle", { keys: i18n.ltr(SHORTCUT_LABELS.toggleDock) })} disabled={ui.settingsOpen} onclick={() => ui.toggleDock()}><Icon name="sbBottom" size={17} filled={ui.showDock && !ui.settingsOpen} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.showRight} aria-label={i18n.t("titlebar.sidePanel", { keys: SHORTCUT_LABELS.toggleRight })} title={i18n.t("titlebar.sidePanelTitle", { keys: i18n.ltr(SHORTCUT_LABELS.toggleRight) })} onclick={() => ui.toggleRight()}><Icon name="sbRight" size={17} filled={ui.showRight} class="rtl:-scale-x-100" /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.zen} aria-label={i18n.t("titlebar.focus", { keys: SHORTCUT_LABELS.toggleZen })} title={i18n.t("titlebar.focusTitle", { keys: i18n.ltr(SHORTCUT_LABELS.toggleZen) })} onclick={() => ui.toggleZen()}><Icon name="zen" size={17} filled={ui.zen} /></button>
      <button type="button" class="icon-btn" aria-label={ui.resolvedTheme === "light" ? i18n.t("titlebar.toDark") : i18n.t("titlebar.toLight")} title={ui.resolvedTheme === "light" ? i18n.t("titlebar.toDark") : i18n.t("titlebar.toLight")} data-testid="theme-toggle" onclick={() => ui.toggleTheme()}><Icon name={ui.resolvedTheme === "light" ? "moon" : "sun"} size={16} /></button>
    </div>
  </div>

  {#if insetAtEnd}
    <span class="-me-2 shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
  {/if}
  <WindowControls />
</header>
