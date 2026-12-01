<!--
  Tasks board: synced Linear / GitHub / Jira issues grouped by status, with
  milestones and priorities. "Focus in orc" is a receipted daemon command
  (`ORC.FOCUS.REQUESTED` live): orc drops a task divider into the project's
  single thread and the canvas jumps there.
-->
<script lang="ts">
  import { openExternal } from "../../shell/open-external";
  import type { TaskItem, TaskPriority, TaskStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";

  const COLUMNS: { id: TaskStatus; label: string }[] = [
    { id: "backlog", label: "Backlog" },
    { id: "todo", label: "Todo" },
    { id: "in_progress", label: "In progress" },
    { id: "in_review", label: "In review" },
    { id: "done", label: "Done" },
  ];
  const PRIORITY: Record<TaskPriority, { label: string; cls: string; bars: number }> = {
    urgent: { label: "Urgent", cls: "text-danger", bars: 4 },
    high: { label: "High", cls: "text-warn", bars: 3 },
    medium: { label: "Medium", cls: "text-fg", bars: 2 },
    low: { label: "Low", cls: "text-muted", bars: 1 },
    none: { label: "No priority", cls: "text-faint", bars: 0 },
  };
  const RANK: Record<TaskPriority, number> = { urgent: 0, high: 1, medium: 2, low: 3, none: 4 };

  let scope = $state<"project" | "all">("all");
  let milestone = $state<string | null>(null);
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);

  const tasks = $derived(
    daemon.state.tasks
      .filter((t) => scope === "all" || t.projectId === daemon.state.activeProjectId)
      .filter((t) => milestone === null || t.milestoneId === milestone)
      .slice()
      .sort((a, b) => RANK[a.priority] - RANK[b.priority]),
  );
  const SOURCE_LABEL: Record<TaskItem["source"], string> = { linear: "Linear", github: "GitHub", jira: "Jira" };
  const sourcesLabel = $derived(
    [...new Set(tasks.map((t) => SOURCE_LABEL[t.source] ?? t.source))].join(", "),
  );
  const issueUnit = $derived(tasks.length === 1 ? i18n.t("tasks.issueSingular") : i18n.t("tasks.issuePlural"));
  const milestones = $derived(daemon.state.milestones.filter((m) => scope === "all" || m.projectId === daemon.state.activeProjectId));
  const projectName = (id: string | null) => daemon.state.projects.find((p) => p.id === id)?.name ?? null;

  async function focus(t: TaskItem): Promise<void> {
    if (!t.projectId) return;
    busy = t.id;
    error = null;
    try {
      const r = await daemon.focusTask(t.id, t.projectId);
      if (r.state === "committed") {
        daemon.selectProject(t.projectId);
        ui.closeView();
      } else {
        error = r.reason ?? `not focused (${r.state})`;
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  async function openIssue(t: TaskItem): Promise<void> {
    if (!t.url) return;
    try {
      await openExternal(t.url);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<div class="flex flex-col gap-4 p-5" data-testid="tasks-board">
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface p-0.5" role="group" aria-label="Scope">
      <button type="button" class="h-7 rounded-md px-3 text-xs font-medium {scope === 'all' ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={scope === "all"} onclick={() => (scope = "all")}>All projects</button>
      <button type="button" class="h-7 rounded-md px-3 text-xs font-medium {scope === 'project' ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={scope === "project"} onclick={() => (scope = "project")}>{daemon.activeProject?.name ?? "This project"}</button>
    </div>
    <span class="text-xs text-muted" data-testid="tasks-summary">
      {sourcesLabel
        ? i18n.t("tasks.syncedFrom", { count: tasks.length, unit: issueUnit, sources: sourcesLabel })
        : i18n.t("tasks.countOnly", { count: tasks.length, unit: issueUnit })}
    </span>
    <button type="button" class="btn btn-sm ms-auto" onclick={() => ui.showSettings("connectors")} data-testid="open-connectors"><Icon name="branch" size={13} />{i18n.t("palette.connectors")}</button>
  </div>

  {#if milestones.length}
    <div class="flex gap-2 overflow-x-auto pb-1" role="group" aria-label="Milestones">
      <button type="button" class="chip shrink-0 {milestone === null ? 'border-accent text-accent' : 'hover:bg-surface-2'}" aria-pressed={milestone === null} onclick={() => (milestone = null)}>All milestones</button>
      {#each milestones as m (m.id)}
        <button type="button" class="card flex min-w-52 shrink-0 flex-col gap-1.5 px-3 py-2 text-left hover:border-border {milestone === m.id ? '!border-accent ring-1 ring-accent' : ''}" aria-pressed={milestone === m.id} onclick={() => (milestone = milestone === m.id ? null : m.id)}>
          <span class="flex items-center justify-between gap-2 text-xs font-medium"><span class="truncate">{m.name}</span><span class="font-mono text-muted">{Math.round(m.progress * 100)}%</span></span>
          <span class="h-1.5 overflow-hidden rounded-full bg-raised"><span class="block h-full rounded-full bg-accent" style:width="{Math.round(m.progress * 100)}%"></span></span>
          <span class="text-2xs text-muted">{m.targetDate ? `Target ${m.targetDate}` : "No target date"}</span>
        </button>
      {/each}
    </div>
  {/if}
  {#if error}<p class="rounded-lg bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">{error}</p>{/if}

  {#if daemon.state.tasks.length === 0}
    <div class="card flex flex-col items-center gap-2 p-8 text-center text-sm text-muted" data-testid="tasks-empty">
      <p class="font-semibold text-fg">{i18n.t("tasks.emptyTitle")}</p>
      <p class="max-w-sm text-xs text-muted">{i18n.t("tasks.emptyBody")}</p>
      <button type="button" class="btn btn-sm mt-1" onclick={() => ui.showSettings("connectors")} data-testid="tasks-connect">
        <Icon name="branch" size={13} />{i18n.t("tasks.connectAction")}
      </button>
    </div>
  {:else}
    <div class="grid min-w-0 grid-cols-[repeat(5,minmax(13rem,1fr))] gap-3 overflow-x-auto pb-2">
      {#each COLUMNS as col (col.id)}
        {@const items = tasks.filter((t) => t.status === col.id)}
        <section class="flex min-w-0 flex-col gap-2 rounded-xl bg-surface-2/60 p-2" aria-label={col.label} data-testid="column-{col.id}">
          <h3 class="flex items-center justify-between px-1 text-xs font-semibold">{col.label}<span class="font-mono text-muted">{items.length}</span></h3>
          {#each items as t (t.id)}
            <article class="card flex flex-col gap-2 p-3" data-testid="task-{t.id}">
              <div class="flex items-center gap-2 text-2xs text-muted">
                <span class="flex items-end gap-px {PRIORITY[t.priority].cls}" role="img" aria-label="Priority {PRIORITY[t.priority].label}" title={PRIORITY[t.priority].label}>
                  {#each [1, 2, 3, 4] as bar (bar)}
                    <span class="w-[3px] rounded-sm {bar <= PRIORITY[t.priority].bars ? 'bg-current' : 'bg-border'}" style:height="{3 + bar * 2}px"></span>
                  {/each}
                </span>
                <button type="button" class="font-mono hover:text-fg hover:underline" title="Open in {t.source}" onclick={() => void openIssue(t)}>{t.id}</button>
                {#if projectName(t.projectId)}<span class="ml-auto truncate">{projectName(t.projectId)}</span>{/if}
              </div>
              <p class="text-[13px] leading-snug font-medium">{t.title}</p>
              {#if t.labels.length}
                <div class="flex flex-wrap gap-1">
                  {#each t.labels as l (l)}
                    <span class="chip !h-5 text-2xs text-muted">{l}</span>
                  {/each}
                </div>
              {/if}
              {#if t.projectId && t.status !== "done"}
                <button type="button" class="btn btn-sm w-full" disabled={busy === t.id} onclick={() => void focus(t)} aria-label="Work on {t.id} in chat">
                  <Icon name="target" size={13} />{busy === t.id ? "Opening…" : "Work on this in chat"}
                </button>
              {/if}
            </article>
          {:else}
            <p class="px-1 py-3 text-center text-2xs text-faint">Empty</p>
          {/each}
        </section>
      {/each}
    </div>
  {/if}
</div>
