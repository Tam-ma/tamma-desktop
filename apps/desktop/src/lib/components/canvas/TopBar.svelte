<script lang="ts">
  import { selectTransport } from "../../ipc/select";
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { attachCommand, isHandoffId } from "../../shell/handoff";
  import { openInTerminal } from "../../shell/actions";
  import Icon from "../primitives/Icon.svelte";
  import QuotaPill from "./QuotaPill.svelte";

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
  const attachTitle = $derived(project && isHandoffId(project.id) ? `Copy "${attachCommand(project.id, cursor)}" to continue this workflow in a terminal` : "");
  let reconnecting = $state(false);

  async function reconnect(): Promise<void> {
    reconnecting = true;
    try {
      await daemon.reconnect(selectTransport());
    } finally {
      reconnecting = false;
    }
  }
</script>

<header class="@container flex h-11 min-w-0 shrink-0 items-center gap-2 overflow-hidden border-b border-border bg-chrome px-3" aria-label="Thread top bar">
  <div class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
    <span class="max-w-44 shrink-0 truncate text-[13px] font-semibold" title={project?.name}>{project?.name ?? "No project"}</span>
    {#if project?.branch}
      <span class="flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md bg-surface-2 px-2 py-1 font-mono text-xs text-muted" data-testid="branch-pill" title={project.branch}>
        <Icon name="branch" size={13} class="shrink-0" />
        <span class="hidden max-w-36 truncate @[64rem]:inline">{project.branch}</span>
        {#if project.pr}
          <span class="flex shrink-0 items-center gap-1 border-l border-border pl-1.5">
            <Icon name="pr" size={13} />PR #{project.pr.number}
            <span class={checksTone} role="img" aria-label="checks {project.pr.checks}"><Icon name={checksGlyph} size={13} stroke={2.25} /></span>
          </span>
        {/if}
      </span>
    {/if}
    {#if daemon.connection.source === "demo"}
      <span class="flex shrink-0 items-center gap-1 whitespace-nowrap rounded-md bg-warn/15 px-2 py-1 text-[11px] font-medium text-warn" title={daemon.connection.note}>
        <Icon name="activity" size={12} stroke={2} /><span class="hidden @[40rem]:inline">Demo data</span>
      </span>
      {#if daemon.connection.native}
        <button type="button" class="btn btn-sm btn-ghost shrink-0" disabled={reconnecting} onclick={() => void reconnect()} title="Retry attaching to tammad">
          <Icon name="refresh" size={13} />{reconnecting ? "Connecting…" : "Connect"}
        </button>
      {/if}
    {:else if live}
      <span
        class="flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md px-2 py-1 text-[11px] font-medium {live.state === 'connected' ? 'bg-ok/12 text-ok' : live.state === 'draining' ? 'bg-warn/15 text-warn' : 'bg-danger/12 text-danger'}"
        title={daemon.connection.note}
        data-testid="live-badge"
      >
        <span class="size-1.5 rounded-full bg-current"></span>
        {live.state === "connected" ? `tammad ${live.daemon?.version ?? ""}` : live.state === "draining" ? "tammad draining" : "tammad offline"}
      </span>
      {#if live.state === "disconnected"}
        <button type="button" class="btn btn-sm btn-ghost shrink-0" disabled={reconnecting} onclick={() => void reconnect()}>
          <Icon name="refresh" size={13} />Reconnect
        </button>
      {/if}
    {/if}
  </div>

  <div class="flex shrink-0 items-center gap-1.5">
    {#if project && isHandoffId(project.id)}
      <button type="button" class="btn btn-sm btn-ghost shrink-0" data-testid="open-in-terminal" title={attachTitle} onclick={() => void openInTerminal(project.id, cursor)}>
        <Icon name="terminal" size={13} /><span class="hidden @[58rem]:inline">Open in terminal</span>
      </button>
    {/if}
    <QuotaPill />
    <div class="ml-0.5 flex shrink-0 items-center gap-0.5 border-l border-border pl-1.5" role="group" aria-label="Pane toggles">
      <button type="button" class="icon-btn" aria-pressed={ui.showLeft} aria-label="Toggle left navigation ({SHORTCUT_LABELS.toggleLeft})" title="Left nav · {SHORTCUT_LABELS.toggleLeft}" onclick={() => ui.toggleLeft()}><Icon name="sbLeft" size={17} filled={ui.showLeft} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.showDock} aria-label="Toggle sub-thread dock ({SHORTCUT_LABELS.toggleDock})" title="Bottom dock · {SHORTCUT_LABELS.toggleDock}" onclick={() => ui.toggleDock()}><Icon name="sbBottom" size={17} filled={ui.showDock} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.showRight} aria-label="Toggle right pane ({SHORTCUT_LABELS.toggleRight})" title="Inspector · {SHORTCUT_LABELS.toggleRight}" onclick={() => ui.toggleRight()}><Icon name="sbRight" size={17} filled={ui.showRight} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.zen} aria-label="Zen focus ({SHORTCUT_LABELS.toggleZen})" title="Zen focus · {SHORTCUT_LABELS.toggleZen}" onclick={() => ui.toggleZen()}><Icon name="zen" size={17} filled={ui.zen} /></button>
      <button type="button" class="icon-btn" aria-label="Switch to {ui.resolvedTheme === 'light' ? 'dark' : 'light'} theme" title="Theme" data-testid="theme-toggle" onclick={() => ui.toggleTheme()}><Icon name={ui.resolvedTheme === "light" ? "moon" : "sun"} size={16} /></button>
    </div>
  </div>
</header>
