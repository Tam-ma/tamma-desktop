<!--
  Tasks board: synced Linear / GitHub / Jira issues grouped by status, with
  milestones and priorities. "Focus in orc" is a receipted daemon command
  (`ORC.FOCUS.REQUESTED` live): orc drops a task divider into the project's
  single thread and the canvas jumps there.
-->
<script lang="ts">
  import type { TaskItem, TaskPriority, TaskStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";

  const COLUMNS: readonly TaskStatus[] = ["backlog", "todo", "in_progress", "in_review", "done"];
  const PRIORITY: Record<TaskPriority, { cls: string; bars: number }> = {
    urgent: { cls: "text-danger", bars: 4 },
    high: { cls: "text-warn", bars: 3 },
    medium: { cls: "text-fg", bars: 2 },
    low: { cls: "text-muted", bars: 1 },
    none: { cls: "text-faint", bars: 0 },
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
        error = r.reason ?? i18n.t("tasks.focusFailed");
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
      await daemon.request("open_externally", { target: { kind: "url", url: t.url } });
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<div class="flex flex-col gap-4 p-5" data-testid="tasks-board">
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface p-0.5" role="group" aria-label={i18n.t("tasks.scope")}>
      <button type="button" class="h-7 rounded-md px-3 text-xs font-medium {scope === 'all' ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={scope === "all"} onclick={() => (scope = "all")}>{i18n.t("tasks.allProjects")}</button>
      <button type="button" class="h-7 rounded-md px-3 text-xs font-medium {scope === 'project' ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={scope === "project"} onclick={() => (scope = "project")}>{daemon.activeProject?.name ?? i18n.t("tasks.thisProject")}</button>
    </div>
    <span class="text-xs text-muted">{i18n.count("tasks.count", tasks.length)}</span>
    <button type="button" class="btn btn-sm ms-auto" onclick={() => ui.showSettings("connectors")} data-testid="open-connectors"><Icon name="branch" size={13} />{i18n.t("palette.connectors")}</button>
  </div>

  {#if milestones.length}
    <div class="flex gap-2 overflow-x-auto pb-1" role="group" aria-label={i18n.t("tasks.milestones")}>
      <button type="button" class="chip shrink-0 {milestone === null ? 'border-accent text-accent' : 'hover:bg-surface-2'}" aria-pressed={milestone === null} onclick={() => (milestone = null)}>{i18n.t("tasks.allMilestones")}</button>
      {#each milestones as m (m.id)}
        <button type="button" class="card flex min-w-52 shrink-0 flex-col gap-1.5 px-3 py-2 text-start hover:border-border {milestone === m.id ? '!border-accent ring-1 ring-accent' : ''}" aria-pressed={milestone === m.id} onclick={() => (milestone = milestone === m.id ? null : m.id)}>
          <span class="flex items-center justify-between gap-2 text-xs font-medium"><span class="truncate">{m.name}</span><span class="font-mono text-muted">{i18n.percent(Math.round(m.progress * 100) / 100)}</span></span>
          <span class="h-1.5 overflow-hidden rounded-full bg-raised"><span class="block h-full rounded-full bg-accent" style:width="{Math.round(m.progress * 100)}%"></span></span>
          <span class="text-2xs text-muted">{m.targetDate ? i18n.t("tasks.target", { date: i18n.ltr(m.targetDate) }) : i18n.t("tasks.noTarget")}</span>
        </button>
      {/each}
    </div>
  {/if}
  {#if error}<p class="rounded-lg bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">{error}</p>{/if}

  {#if daemon.state.tasks.length === 0}
    <div class="card p-8 text-center text-sm text-muted">
      {daemon.isLive ? i18n.t("tasks.emptyLive") : i18n.t("tasks.empty")}
    </div>
  {:else}
    <div class="grid min-w-0 grid-cols-[repeat(5,minmax(13rem,1fr))] gap-3 overflow-x-auto pb-2">
      {#each COLUMNS as col (col)}
        {@const items = tasks.filter((t) => t.status === col)}
        <section class="flex min-w-0 flex-col gap-2 rounded-xl bg-surface-2/60 p-2" aria-label={i18n.t(`tasks.status.${col}`)} data-testid="column-{col}">
          <h3 class="flex items-center justify-between px-1 text-xs font-semibold">{i18n.t(`tasks.status.${col}`)}<span class="font-mono text-muted">{i18n.number(items.length)}</span></h3>
          {#each items as t (t.id)}
            <article class="card flex flex-col gap-2 p-3" data-testid="task-{t.id}">
              <div class="flex items-center gap-2 text-2xs text-muted">
                <span class="flex items-end gap-px {PRIORITY[t.priority].cls}" role="img" aria-label={i18n.t("tasks.priority", { priority: i18n.t(`tasks.priority.${t.priority}`) })} title={i18n.t(`tasks.priority.${t.priority}`)}>
                  {#each [1, 2, 3, 4] as bar (bar)}
                    <span class="w-[3px] rounded-sm {bar <= PRIORITY[t.priority].bars ? 'bg-current' : 'bg-border'}" style:height="{3 + bar * 2}px"></span>
                  {/each}
                </span>
                <button type="button" class="font-mono hover:text-fg hover:underline" dir="ltr" title={i18n.t("tasks.openIn", { source: t.source })} onclick={() => void openIssue(t)}>{t.id}</button>
                {#if projectName(t.projectId)}<span class="ms-auto truncate">{projectName(t.projectId)}</span>{/if}
              </div>
              <p class="text-[13px] leading-snug font-medium" dir="auto">{t.title}</p>
              {#if t.labels.length}
                <div class="flex flex-wrap gap-1">
                  {#each t.labels as l (l)}
                    <span class="chip !h-5 text-2xs text-muted">{l}</span>
                  {/each}
                </div>
              {/if}
              {#if t.projectId && t.status !== "done"}
                <button type="button" class="btn btn-sm w-full" disabled={busy === t.id} onclick={() => void focus(t)} aria-label={i18n.t("tasks.workOnLabel", { id: t.id })}>
                  <Icon name="target" size={13} />{busy === t.id ? i18n.t("tasks.opening") : i18n.t("tasks.workOn")}
                </button>
              {/if}
            </article>
          {:else}
            <p class="px-1 py-3 text-center text-2xs text-faint">{i18n.t("tasks.columnEmpty")}</p>
          {/each}
        </section>
      {/each}
    </div>
  {/if}
</div>
