<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import { DropdownMenu } from "bits-ui";
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import type { SubThreadStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import StatusDot from "../primitives/StatusDot.svelte";
  import SubThreadView from "./SubThreadView.svelte";
  import TerminalPane from "./TerminalPane.svelte";
  import ThreadTreeInspector from "./ThreadTreeInspector.svelte";
  import type { DockPanel } from "../../stores/ui.svelte";
  import { SHORTCUT_LABELS } from "../../keybindings";

  const PANELS: { id: DockPanel; icon: "message" | "terminal" | "threads" }[] = [
    { id: "threads", icon: "message" },
    { id: "terminal", icon: "terminal" },
    { id: "tree", icon: "threads" },
  ];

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
  const statusLabel = (status: SubThreadStatus): string => i18n.t(`agents.status.${status}`);

  function select(id: string, e?: MouseEvent): void {
    daemon.markAgentMessagesRead(id);
    if (ui.dockSplit && e?.altKey) ui.dockSplitTab = id;
    else ui.dockTab = id;
  }
</script>

<section class="flex h-full min-h-0 flex-col bg-bg" aria-label={i18n.t("dock.label")} data-testid="subthread-dock" data-focus-region="dock" tabindex="-1">
  <div class="flex h-10 shrink-0 items-center gap-1 bg-chrome px-2">
    <div class="seg me-1.5" role="radiogroup" aria-label={i18n.t("dock.panel")}>
      {#each PANELS as p (p.id)}
        <button type="button" role="radio" aria-checked={ui.dockPanel === p.id} aria-label={i18n.t(`dock.panel.${p.id}`)} title={i18n.t(`dock.panel.${p.id}`)} onclick={() => ui.setDockPanel(p.id)}><Icon name={p.icon} size={13} /></button>
      {/each}
    </div>
    {#if ui.dockPanel === "threads"}
    <div class="flex min-w-0 items-center gap-1 overflow-x-auto" role="tablist" aria-label={i18n.t("dock.active")}>
    {#each tabs as sub (sub.id)}
      <button
        type="button"
        role="tab"
        aria-selected={primary?.id === sub.id}
        class="flex h-7 shrink-0 items-center gap-1.5 rounded-control px-2.5 text-xs font-medium transition-colors {primary?.id === sub.id ? 'bg-active text-fg' : 'text-muted hover:bg-hover hover:text-fg'}"
        onclick={(e) => select(sub.id, e)}
      >
        <StatusDot tone={tone[sub.status]} label={statusLabel(sub.status)} /><bdi>@{sub.agent}</bdi>
        {#if daemon.hasUnreadAgentMessages(sub.id)}
          <span
            class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
            data-testid="unread-agent-dot"
            role="img"
            aria-label={i18n.t("agentMessage.unread")}
            title={i18n.t("agentMessage.unread")}
          ></span>
        {/if}
      </button>
    {/each}
    {#if tabs.length === 0}<span class="flex items-center gap-1.5 px-2 text-xs text-muted">{i18n.t("dock.noneNow")}</span>{/if}
    </div>
    {:else}
      <span class="text-xs font-medium text-muted">{ui.dockPanel === "terminal" ? i18n.t("dock.terminals") : i18n.t("dock.panel.tree")}</span>
    {/if}

    <div class="ml-auto flex items-center gap-1">
      <DropdownMenu.Root>
        <DropdownMenu.Trigger class="flex h-7 items-center gap-1 rounded-control px-2 text-xs font-medium text-muted transition-colors hover:bg-hover hover:text-fg disabled:opacity-40" disabled={done.length === 0 || ui.dockPanel !== "threads"} aria-label={i18n.t("dock.doneLabel", { count: done.length })}>
          <Icon name="checkCircle" size={13} />{i18n.t("dock.done", { count: done.length })}<Icon name="chevronDown" size={12} />
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content class="pop-surface z-50 min-w-56 p-1 text-xs" sideOffset={4}>
            {#each done as sub (sub.id)}
              <DropdownMenu.Item class="cursor-default rounded-control px-2 py-1.5 data-highlighted:bg-active" onSelect={() => (ui.dockTab = sub.id)}>
                <bdi>@{sub.agent}</bdi> — <bdi>{sub.title}</bdi>
              </DropdownMenu.Item>
            {/each}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      <span class="mx-0.5 h-5 w-px bg-line" aria-hidden="true"></span>
      <button type="button" class="icon-btn" aria-pressed={ui.dockSplit} aria-label={i18n.t("dock.split")} title={i18n.t("dock.splitTitle")} onclick={() => ui.toggleDockSplit()}><Icon name="split" size={16} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.dockMode === "maximized"} aria-label={ui.dockMode === "maximized" ? i18n.t("window.restore") : i18n.t("window.maximize")} title={ui.dockMode === "maximized" ? i18n.t("window.restore") : i18n.t("window.maximize")} onclick={() => ui.toggleDockMaximize()}><Icon name={ui.dockMode === "maximized" ? "minimize" : "maximize"} size={16} /></button>
      <button type="button" class="icon-btn" aria-label={i18n.t("dock.collapse", { keys: SHORTCUT_LABELS.toggleDock })} title={i18n.t("dock.collapseTitle", { keys: i18n.ltr(SHORTCUT_LABELS.toggleDock) })} onclick={() => ui.setDockMode("collapsed")}><Icon name="chevronDown" size={16} /></button>
    </div>
  </div>

  <div class="min-h-0 flex-1">
    {#if ui.dockPanel === "terminal"}
      <TerminalPane />
    {:else if ui.dockPanel === "tree"}
      <ThreadTreeInspector />
    {:else if !primary}
      <div class="flex h-full flex-col items-center justify-center gap-1 px-6 text-center" data-testid="dock-empty"><p class="text-[13px] font-medium">{i18n.t("dock.emptyTitle")}</p><p class="text-xs text-muted">{i18n.t("dock.emptyBody")}</p></div>
    {:else if ui.dockSplit && secondary}
      <PaneGroup direction="horizontal">
        <Pane defaultSize={50} minSize={20}>{#key primary.id}<SubThreadView sub={primary} />{/key}</Pane>
        <PaneResizer />
        <Pane defaultSize={50} minSize={20}>{#key secondary.id}<SubThreadView sub={secondary} />{/key}</Pane>
      </PaneGroup>
    {:else}
      {#key primary.id}<SubThreadView sub={primary} />{/key}
    {/if}
  </div>
</section>

