<!--
  Global views (Config Studio · Usage & Limits · Tasks · Reading Room)
  render inside the center zone, so the left nav, right pane and sub-thread
  dock — the locked 4-zone shell — stay exactly where they are. Esc returns
  to the orc thread.
-->
<script lang="ts">
  import { ui, type GlobalView } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ConfigStudio from "./ConfigStudio.svelte";
  import UsageLimits from "./UsageLimits.svelte";
  import ReadingRoom from "./ReadingRoom.svelte";
  import TasksBoard from "./TasksBoard.svelte";
  import KeybindingsEditor from "./KeybindingsEditor.svelte";

  const META: Record<Exclude<GlobalView, "orc">, { title: string; subtitle: string; icon: IconName }> = {
    config: { title: "Config Studio", subtitle: "Presets, routing priorities and role policy — no TOML required.", icon: "settings" },
    providers: { title: "Usage & Limits", subtitle: "Tokens and API-equivalent cost, pooled subscription windows and the failover chain.", icon: "usage" },
    tasks: { title: "Tasks", subtitle: "Synced issues and milestones — focus orc on any of them in one click.", icon: "kanban" },
    inbox: { title: "Reading Room", subtitle: "Every Lawh decision waiting on a human, across projects.", icon: "book" },
    keybindings: { title: "Keybindings", subtitle: "Rebind any shortcut; conflicts are refused and every change can be reset.", icon: "command" },
  };
  const view = $derived(ui.view === "orc" ? null : ui.view);
  const meta = $derived(view ? META[view] : null);

  function onKeydown(e: KeyboardEvent): void {
    if (e.key !== "Escape" || e.defaultPrevented) return;
    // Escape while recording a shortcut cancels the recording, not the view.
    if (document.querySelector("[data-testid=keybindings-editor] .animate-pulse")) return;
    const t = e.target instanceof Element ? e.target : null;
    if (t?.closest("[role=dialog], [data-popover-content]")) return;
    // Only when focus is in the view (or nowhere) — Esc in the dock or right pane stays theirs.
    if (t && t !== document.body && t !== document.documentElement && !t.closest("[data-testid=global-view]")) return;
    e.preventDefault();
    ui.closeView();
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if view && meta}
  <section class="flex h-full min-h-0 flex-col bg-bg" aria-label={meta.title} data-testid="global-view" data-view={view}>
    <div class="flex shrink-0 items-center gap-3 border-b border-border px-5 py-3">
      <span class="flex size-9 items-center justify-center rounded-lg bg-raised text-accent"><Icon name={meta.icon} size={20} /></span>
      <div class="min-w-0 flex-1">
        <h1 class="text-base leading-tight font-semibold">{meta.title}</h1>
        <p class="truncate text-xs text-muted">{meta.subtitle}</p>
      </div>
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.closeView()} aria-label="Back to orc thread (Esc)">
        <Icon name="arrowLeft" size={14} />Back to orc <span class="kbd">Esc</span>
      </button>
    </div>
    <div class="min-h-0 flex-1 overflow-y-auto">
      {#if view === "config"}
        <ConfigStudio />
      {:else if view === "providers"}
        <UsageLimits />
      {:else if view === "tasks"}
        <TasksBoard />
      {:else if view === "keybindings"}
        <KeybindingsEditor />
      {:else}
        <ReadingRoom />
      {/if}
    </div>
  </section>
{/if}
