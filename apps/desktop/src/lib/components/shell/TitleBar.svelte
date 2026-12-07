<!--
  The window's single top row (visual system §6): thread title, panel toggles
  and, on Windows / Linux, the window buttons. It is the title bar — the OS one
  is off — so the row is a drag region; interactive children are not.

  It spans the conversation and the side panel. The sidebar draws its own
  header in the same row; when the sidebar is hidden this bar takes over the
  "show sidebar" button and, on macOS, the inset that clears the traffic lights.
-->
<script lang="ts">
  import ProjectMenus from "./ProjectMenus.svelte";
  import { selectTransport } from "../../ipc/select";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { i18n } from "../../i18n/i18n.svelte";
  import { announcer } from "../../a11y/announcer.svelte";
  import { connectionTitle, startErrorCopy, type StartErrorCode } from "../../welcome/start-error";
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
  const attachTitle = $derived(project && isHandoffId(project.id) ? `Copy "${attachCommand(project.id, cursor)}" to continue this work in a terminal` : "");
  const reconnecting = $derived(daemon.retry?.phase === "running");
  /**
   * The one retry result (`daemon.retry`), whichever surface pressed it; the
   * store clears it when it goes stale. A success hides itself here after a few seconds.
   */
  let hiddenAt = $state<number | null>(null);
  const result = $derived.by((): { ok: boolean; code: StartErrorCode | null } | null => {
    const r = daemon.retry;
    if (!r || r.phase === "running" || r.at === hiddenAt) return null;
    return { ok: r.phase === "connected", code: r.code };
  });
  $effect(() => {
    const r = daemon.retry;
    if (r?.phase !== "connected") return;
    const timer = setTimeout(() => (hiddenAt = r.at), 4000);
    return () => clearTimeout(timer);
  });
  // The traffic lights are always at the window's physical top-left. Left-to-right
  // that is the sidebar header (or this bar's start when the sidebar is hidden);
  // right-to-left the sidebar moves to the right, so it is this bar's end.
  const insetAtStart = $derived(windowChrome.trafficLights && i18n.dir === "ltr" && !ui.showLeft);
  const insetAtEnd = $derived(windowChrome.trafficLights && i18n.dir === "rtl");

  async function reconnect(): Promise<void> {
    const outcome = await daemon.retryConnection(selectTransport());
    // `busy`: a retry was already running; it announces its own result.
    if (outcome === "connected") announcer.announce("transport", { state: "connected" });
    else if (outcome === "failed") announcer.announce("error", { message: i18n.t("titlebar.reconnectFailed", { code: daemon.retry?.code ?? "START.UNKNOWN" }) });
  }
</script>

<header
  class="@container flex min-w-0 shrink-0 items-center gap-2 overflow-hidden bg-bg ps-3 {windowChrome.customControls ? '' : 'pe-2'}"
  style:height="var(--titlebar-height)"
  aria-label="Title bar"
  data-testid="title-bar"
  data-platform={windowChrome.platform}
  data-tauri-drag-region
>
  {#if insetAtStart}
    <span class="-ms-3 shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
  {/if}
  {#if !ui.showLeft}
    <button type="button" class="icon-btn" aria-pressed={ui.showLeft} aria-label="Toggle left navigation ({SHORTCUT_LABELS.toggleLeft})" title="Show sidebar · {SHORTCUT_LABELS.toggleLeft}" onclick={() => ui.toggleLeft()} data-testid="sidebar-show"><Icon name="sbLeft" size={17} filled={ui.showLeft} /></button>
  {/if}

  <ProjectMenus />
  <div class="flex min-w-0 items-center gap-2.5 overflow-hidden" data-tauri-drag-region="deep">
    {#if project?.branch}
      <span class="flex shrink-0 items-center gap-1.5 whitespace-nowrap font-mono text-xs text-faint" data-testid="branch-pill" title={project.branch} data-tauri-drag-region>
        <Icon name="branch" size={13} class="shrink-0" />
        <span class="hidden max-w-40 truncate @[60rem]:inline" data-tauri-drag-region>{project.branch}</span>
        {#if project.pr}
          <span class="flex shrink-0 items-center gap-1 font-sans text-muted" data-tauri-drag-region>
            <span class="text-dim" aria-hidden="true">·</span>
            PR #{project.pr.number}
            <span class={checksTone} role="img" aria-label="checks {project.pr.checks}"><Icon name={checksGlyph} size={13} stroke={2.25} /></span>
          </span>
        {/if}
      </span>
    {/if}
    {#if live && live.state !== "connected"}
      <span
        class="flex shrink-0 items-center gap-1.5 whitespace-nowrap text-xs font-medium {live.state === 'draining' ? 'text-warn' : 'text-danger'}"
        title={connectionTitle(daemon.connection, live)}
        data-testid="live-badge"
        data-tauri-drag-region
      >
        <span class="size-1.5 rounded-full bg-current"></span>
        {live.state === "draining" ? "Finishing up before stopping" : "Not connected"}
      </span>
      {#if live.state === "disconnected"}
        <button type="button" class="btn btn-sm shrink-0" disabled={reconnecting} aria-busy={reconnecting} onclick={() => void reconnect()} data-testid="titlebar-reconnect">
          <Icon name="refresh" size={13} class={reconnecting ? "animate-spin" : ""} />{reconnecting ? i18n.t("titlebar.reconnecting") : i18n.t("titlebar.reconnect")}
        </button>
      {/if}
    {/if}
    {#if result && !reconnecting && (result.ok ? live?.state === "connected" : live?.state !== "connected")}
      <span
        class="shrink-0 whitespace-nowrap text-xs {result.ok ? 'text-ok' : 'text-warn'}"
        role="status"
        title={result.code ? i18n.t(startErrorCopy(result.code).reason) : undefined}
        data-testid="titlebar-reconnect-result"
        data-result={result.ok ? "connected" : "failed"}
        data-tauri-drag-region
      >{result.ok ? i18n.t("titlebar.reconnected") : i18n.t("titlebar.reconnectFailed", { code: result.code ?? "START.UNKNOWN" })}</span>
    {/if}
  </div>

  <span class="min-w-4 flex-1 self-stretch" data-tauri-drag-region></span>

  <div class="flex shrink-0 items-center gap-1">
    {#if project && isHandoffId(project.id)}
      <button type="button" class="btn btn-sm btn-ghost shrink-0" data-testid="open-in-terminal" title={attachTitle} onclick={() => void openInTerminal(project.id, cursor)}>
        <Icon name="terminal" size={13} /><span class="hidden @[58rem]:inline">Open in terminal</span>
      </button>
    {/if}
    <QuotaPill />
    <div class="flex shrink-0 items-center gap-0.5" role="group" aria-label="Panels">
      <button type="button" class="icon-btn" aria-pressed={ui.showDock && !ui.settingsOpen} aria-label="Toggle sub-agent panel ({SHORTCUT_LABELS.toggleDock})" title={ui.settingsOpen ? "The sub-agent panel is hidden while Settings is open" : `Sub-agents · ${SHORTCUT_LABELS.toggleDock}`} disabled={ui.settingsOpen} onclick={() => ui.toggleDock()} data-testid="toggle-dock"><Icon name="sbBottom" size={17} filled={ui.showDock && !ui.settingsOpen} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.showRight} aria-label="Toggle side panel ({SHORTCUT_LABELS.toggleRight})" title="Side panel · {SHORTCUT_LABELS.toggleRight}" onclick={() => ui.toggleRight()} data-testid="toggle-right"><Icon name="sbRight" size={17} filled={ui.showRight} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.zen} aria-label="Focus mode ({SHORTCUT_LABELS.toggleZen})" title="Focus mode · {SHORTCUT_LABELS.toggleZen}" onclick={() => ui.toggleZen()} data-testid="toggle-zen"><Icon name="zen" size={17} filled={ui.zen} /></button>
      <button type="button" class="icon-btn" aria-label="Switch to {ui.resolvedTheme === 'light' ? 'dark' : 'light'} theme" title="Switch to {ui.resolvedTheme === 'light' ? 'dark' : 'light'} theme" data-testid="theme-toggle" onclick={() => ui.toggleTheme()}><Icon name={ui.resolvedTheme === "light" ? "moon" : "sun"} size={16} /></button>
    </div>
  </div>

  {#if insetAtEnd}
    <span class="-me-2 shrink-0 self-stretch" style:width="var(--traffic-light-inset)" data-testid="traffic-light-inset" data-tauri-drag-region></span>
  {/if}
  <WindowControls />
</header>
