<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import TamStamp from "../primitives/TamStamp.svelte";
  import { DropdownMenu } from "bits-ui";
  import { Pane, PaneGroup, PaneResizer } from "paneforge";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { SubThreadStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { dockStatusLabel, isLeadAllDone, plainDockErrorReason } from "../../workflows/completion";
  import StatusDot from "../primitives/StatusDot.svelte";
  import WaitingOnOrchestrator from "./WaitingOnOrchestrator.svelte";
  import SubThreadView from "./SubThreadView.svelte";
  import TerminalPane from "./TerminalPane.svelte";
  import ThreadTreeInspector from "./ThreadTreeInspector.svelte";
  import type { DockPanel } from "../../stores/ui.svelte";
  import { SHORTCUT_LABELS } from "../../keybindings";

  const PANELS: { id: DockPanel; label: string; icon: "message" | "terminal" | "threads" }[] = [
    { id: "threads", label: "Sub-agents", icon: "message" },
    { id: "terminal", label: "Terminal", icon: "terminal" },
    { id: "tree", label: "Thread tree", icon: "threads" },
  ];

  const tabs = $derived(daemon.activeSubThreads);
  const done = $derived(daemon.doneSubThreads);
  const all = $derived(daemon.projectSubThreads);

  // Fall back to the first active tab (or an all_done lead run) when the selection disappears.
  const primary = $derived(
    all.find((s) => s.id === ui.dockTab) ??
      tabs[0] ??
      done.find((s) => isLeadAllDone(s, all, daemon.state.completions)) ??
      null,
  );
  const secondary = $derived(
    all.find((s) => s.id === ui.dockSplitTab && s.id !== primary?.id) ?? tabs.find((s) => s.id !== primary?.id) ?? null,
  );
  const hasLeadAllDone = $derived(done.some((s) => isLeadAllDone(s, all, daemon.state.completions)));

  const tone: Record<SubThreadStatus, "running" | "waiting" | "error" | "done"> = {
    running: "running",
    waiting: "waiting",
    error: "error",
    done: "done",
  };

  function select(id: string, e?: MouseEvent): void {
    daemon.markAgentMessagesRead(id);
    if (ui.dockSplit && e?.altKey) ui.dockSplitTab = id;
    else ui.dockTab = id;
  }
</script>

<section class="flex h-full min-h-0 flex-col bg-bg" aria-label="Sub-agent panel" data-testid="subthread-dock" data-focus-region="dock" tabindex="-1">
  <div class="flex h-10 shrink-0 items-center gap-1 bg-chrome px-2">
    <div class="seg me-1.5" role="radiogroup" aria-label="Panel">
      {#each PANELS as p (p.id)}
        <button type="button" role="radio" aria-checked={ui.dockPanel === p.id} aria-label={p.label} title={p.label} onclick={() => ui.setDockPanel(p.id)} data-testid="dock-panel-{p.id}"><Icon name={p.icon} size={13} /></button>
      {/each}
    </div>
    {#if ui.dockPanel === "threads"}
    <div class="flex min-w-0 items-center gap-1 overflow-x-auto" role="tablist" aria-label="Active sub-threads">
    {#each tabs as sub (sub.id)}
      <button
        type="button"
        role="tab"
        aria-selected={primary?.id === sub.id}
        data-testid="dock-tab-{sub.id}"
        class="flex h-7 shrink-0 items-center gap-1.5 rounded-control px-2.5 text-xs font-medium transition-colors {primary?.id === sub.id ? 'bg-active text-fg' : 'text-muted hover:bg-hover hover:text-fg'}"
        onclick={(e) => select(sub.id, e)}
      >
        <StatusDot tone={tone[sub.status]} label={dockStatusLabel(sub.status)} />{sub.workflowStage ? sub.title : `@${sub.agent}`}
        {#if sub.status === "error"}<span class="max-w-48 truncate text-danger" data-testid="dock-error-reason">{plainDockErrorReason(sub)}</span>{/if}
        {#if daemon.hasUnreadAgentMessages(sub.id)}
          <span
            class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
            data-testid="unread-agent-dot"
            role="img"
            aria-label="Unread message from agent"
            title="Unread message from agent"
          ></span>
        {/if}
      </button>
    {/each}
    {#if tabs.length === 0}<span class="flex items-center gap-1.5 px-2 text-xs text-muted">No agents working right now</span>{/if}
    </div>
    {:else}
      <span class="text-xs font-medium text-muted">{ui.dockPanel === "terminal" ? "Terminals" : "Thread tree"}</span>
    {/if}

    <div class="ml-auto flex items-center gap-1">
      <DropdownMenu.Root>
        <DropdownMenu.Trigger class="flex h-7 items-center gap-1 rounded-control px-2 text-xs font-medium text-muted transition-colors hover:bg-hover hover:text-fg disabled:opacity-40" disabled={done.length === 0 || ui.dockPanel !== "threads"} aria-label="Done sub-threads ({done.length})" data-testid="dock-done-menu">
          {#if hasLeadAllDone}<TamStamp size={14} animate={false} interactive={false} />{:else}<Icon name="checkCircle" size={13} />{/if}Done {done.length}<Icon name="chevronDown" size={12} />
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content preventScroll={false} class="pop-surface z-50 min-w-56 p-1 text-xs" sideOffset={4}>
            {#each done as sub (sub.id)}
              <DropdownMenu.Item class="flex cursor-default items-center gap-1.5 rounded-control px-2 py-1.5 data-highlighted:bg-active" onSelect={() => (ui.dockTab = sub.id)} data-testid="dock-done-{sub.id}">
                {#if isLeadAllDone(sub, all, daemon.state.completions)}
                  <TamStamp size={16} animate={false} interactive={false} />
                {:else}
                  <span class="text-ok" aria-label={i18n.t("dock.status.done")} data-testid="dock-subagent-done">✓</span>
                {/if}
                <span class="truncate">{sub.workflowStage ? sub.title : `@${sub.agent}`}{!sub.workflowStage && sub.title ? ` — ${sub.title}` : ""}</span>
              </DropdownMenu.Item>
            {/each}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      <span class="mx-0.5 h-5 w-px bg-line" aria-hidden="true"></span>
      <button type="button" class="icon-btn" aria-pressed={ui.dockSplit} aria-label="2-up split" title="Show two side by side (Alt-click a tab to fill the second)" onclick={() => ui.toggleDockSplit()} data-testid="dock-split"><Icon name="split" size={16} /></button>
      <button type="button" class="icon-btn" aria-pressed={ui.dockMode === "maximized"} aria-label="Maximize panel" title={ui.dockMode === "maximized" ? "Restore" : "Maximize"} onclick={() => ui.toggleDockMaximize()} data-testid="dock-maximize"><Icon name={ui.dockMode === "maximized" ? "minimize" : "maximize"} size={16} /></button>
      <button type="button" class="icon-btn" aria-label="Collapse panel ({SHORTCUT_LABELS.toggleDock})" title="Collapse · {SHORTCUT_LABELS.toggleDock}" onclick={() => ui.setDockMode("collapsed")} data-testid="dock-collapse"><Icon name="chevronDown" size={16} /></button>
    </div>
  </div>

  <div class="max-h-[35%] overflow-auto px-3"><WaitingOnOrchestrator projectId={daemon.chatProjectId} /></div>
  <div class="min-h-0 flex-1">
    {#if ui.dockPanel === "terminal"}
      <TerminalPane />
    {:else if ui.dockPanel === "tree"}
      <ThreadTreeInspector />
    {:else if !primary}
      <div class="flex h-full flex-col items-center justify-center gap-1 px-6 text-center" data-testid="dock-empty"><p class="text-[13px] font-medium">No agents working yet</p><p class="text-xs text-muted">When Tamma hands part of a task to another agent, its live output shows up here.</p></div>
    {:else if ui.dockSplit && secondary}
      <PaneGroup direction="horizontal">
        <Pane defaultSize={50} minSize={20}>{#key primary.id}<SubThreadView sub={primary} />{/key}</Pane>
        <PaneResizer aria-label={i18n.t("pane.resize.split")} data-testid="resize-dock-split" />
        <Pane defaultSize={50} minSize={20}>{#key secondary.id}<SubThreadView sub={secondary} />{/key}</Pane>
      </PaneGroup>
    {:else}
      {#key primary.id}<SubThreadView sub={primary} />{/key}
    {/if}
  </div>
</section>

