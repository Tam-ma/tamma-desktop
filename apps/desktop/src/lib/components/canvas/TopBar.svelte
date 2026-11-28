<script lang="ts">
  import { SHORTCUT_LABELS } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import AutonomyDial from "./AutonomyDial.svelte";
  import QuotaPill from "./QuotaPill.svelte";

  const project = $derived(daemon.activeProject);
  const checksTone = $derived(
    project?.pr?.checks === "passing" ? "text-ok" : project?.pr?.checks === "failing" ? "text-danger" : "text-warn",
  );
  const checksGlyph = $derived(
    project?.pr?.checks === "passing" ? "✓" : project?.pr?.checks === "failing" ? "✕" : "●",
  );
</script>

<header class="flex h-9 shrink-0 items-center gap-2 border-b border-border bg-surface px-3" aria-label="Thread top bar">
  <span class="truncate font-semibold">{project?.name ?? "No project"}</span>
  {#if project?.branch}
    <span class="flex items-center gap-1 truncate rounded-md bg-surface-2 px-2 py-0.5 font-mono text-xs text-muted" data-testid="branch-pill">
      ⎇ {project.branch}
      {#if project.pr}
        <span>· PR #{project.pr.number}</span>
        <span class={checksTone} aria-label="checks {project.pr.checks}">{checksGlyph}</span>
      {/if}
    </span>
  {/if}
  {#if daemon.connection.source === "demo"}
    <span class="rounded bg-warn/15 px-1.5 py-0.5 text-[11px] text-warn" title={daemon.connection.note}>Demo data</span>
  {/if}

  <div class="ml-auto flex items-center gap-2">
    <AutonomyDial />
    <QuotaPill />
    <div class="flex items-center gap-0.5" role="group" aria-label="Pane toggles">
      <button type="button" class="pane-toggle" aria-pressed={ui.showLeft} aria-label="Toggle left navigation ({SHORTCUT_LABELS.toggleLeft})" title="Left nav {SHORTCUT_LABELS.toggleLeft}" onclick={() => ui.toggleLeft()}>◧</button>
      <button type="button" class="pane-toggle" aria-pressed={ui.showDock} aria-label="Toggle sub-thread dock ({SHORTCUT_LABELS.toggleDock})" title="Sub-thread dock {SHORTCUT_LABELS.toggleDock}" onclick={() => ui.toggleDock()}>⬓</button>
      <button type="button" class="pane-toggle" aria-pressed={ui.showRight} aria-label="Toggle right pane ({SHORTCUT_LABELS.toggleRight})" title="Right pane {SHORTCUT_LABELS.toggleRight}" onclick={() => ui.toggleRight()}>◨</button>
      <button type="button" class="pane-toggle" aria-pressed={ui.zen} aria-label="Zen focus ({SHORTCUT_LABELS.toggleZen})" title="Zen focus {SHORTCUT_LABELS.toggleZen}" onclick={() => ui.toggleZen()}>⌘\</button>
    </div>
  </div>
</header>

<style>
  .pane-toggle {
    border-radius: 0.375rem;
    padding: 0.125rem 0.375rem;
    color: var(--color-muted);
    font-size: 0.8rem;
  }
  .pane-toggle:hover {
    background: var(--color-surface-2);
  }
  .pane-toggle[aria-pressed="true"] {
    color: var(--color-fg);
    background: var(--color-raised);
  }
</style>
