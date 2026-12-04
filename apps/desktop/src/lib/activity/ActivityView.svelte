<script lang="ts">
  import { untrack } from "svelte";
  import { daemon } from "../stores/daemon.svelte";
  import { ui } from "../stores/ui.svelte";
  import { i18n } from "../i18n/i18n.svelte";
  import { openExternal } from "../shell/open-external";
  import Icon, { type IconName } from "../components/primitives/Icon.svelte";
  import TamStamp from "../components/primitives/TamStamp.svelte";
  import ActivityReplay from "./ActivityReplay.svelte";
  import {
    activityActionLabel,
    activityTitle,
    compareActivitySeq,
    mergeActivityItems,
    normalizeActivityPage,
    normalizeActivityUpdates,
    requestFacetLabel,
    type ActivityFacets,
    type ActivityFilterKind,
    type ActivityItem,
  } from "./model";

  const project = $derived(daemon.activeProject);
  let items = $state<ActivityItem[]>([]);
  let facets = $state<ActivityFacets>({ runs: [], agents: [] });
  let runFilter = $state("");
  let agentFilter = $state("");
  let kindFilter = $state<ActivityFilterKind>("all");
  let onlyTamma = $state(false);
  let cursor = $state("0");
  let olderCursor = $state<string | null>(null);
  let hasMore = $state(false);
  let loading = $state(true);
  let olderLoading = $state(false);
  let liveBusy = $state(false);
  let failed = $state(false);
  let loadedKey = $state("");
  let expanded = $state<Record<string, boolean>>({});
  let replayRun = $state<string | null>(null);
  let generation = 0;

  const filterKey = $derived(JSON.stringify([project?.id ?? "", runFilter, agentFilter, kindFilter, onlyTamma]));
  const hasFilters = $derived(Boolean(runFilter || agentFilter || onlyTamma) || kindFilter !== "all");
  const time = (at: string) => new Date(at).toLocaleString();
  const icon = (item: ActivityItem): IconName => {
    if (item.doneStamp) return "checkCircle";
    switch (item.category) {
      case "message": return "message";
      case "run": return "play";
      case "agent": return "threads";
      case "decision":
      case "approval": return "vote";
      case "change": return "fileDiff";
      case "error": return "alert";
      case "account": return "swap";
      case "usage": return "usage";
      case "completion": return "checkCircle";
    }
  };

  function filters(projectId: string) {
    return {
      project_id: projectId,
      ...(runFilter ? { run_id: runFilter } : {}),
      ...(agentFilter ? { agent: agentFilter } : {}),
      kind: kindFilter,
      only_tamma: onlyTamma,
    };
  }

  async function load(key = filterKey): Promise<void> {
    const projectId = project?.id;
    if (!projectId) return;
    const request = ++generation;
    olderLoading = false;
    loading = true;
    failed = false;
    try {
      const raw = await daemon.call({ op: "activity_list", ...filters(projectId), limit: 50 });
      if (request !== generation || key !== filterKey) return;
      const page = normalizeActivityPage(raw);
      items = page.items;
      facets = page.facets;
      cursor = page.head;
      olderCursor = page.nextBeforeSeq;
      hasMore = page.hasMore;
      loadedKey = key;
      expanded = {};
    } catch {
      if (request === generation && key === filterKey) {
        failed = true;
        items = [];
        loadedKey = "";
      }
    } finally {
      if (request === generation) loading = false;
    }
  }

  async function loadOlder(): Promise<void> {
    const projectId = project?.id;
    if (!projectId || !olderCursor || olderLoading) return;
    olderLoading = true;
    const key = filterKey;
    const request = generation;
    try {
      const raw = await daemon.call({ op: "activity_list", ...filters(projectId), before_seq: olderCursor, limit: 50 });
      if (request !== generation || key !== filterKey) return;
      const page = normalizeActivityPage(raw);
      items = mergeActivityItems(items, page.items);
      olderCursor = page.nextBeforeSeq;
      hasMore = page.hasMore;
      facets = page.facets;
    } catch {
      if (request === generation && key === filterKey) failed = true;
    } finally {
      if (request === generation) olderLoading = false;
    }
  }

  async function refreshLive(key: string): Promise<void> {
    const projectId = project?.id;
    if (!projectId || liveBusy) return;
    liveBusy = true;
    const request = generation;
    let after = cursor;
    try {
      for (let count = 0; count < 10; count += 1) {
        const raw = await daemon.call({ op: "activity_updates", ...filters(projectId), after_seq: after, limit: 100 });
        if (request !== generation || key !== filterKey || loadedKey !== key) return;
        const page = normalizeActivityUpdates(raw, after);
        if (page.reset) {
          await load(key);
          return;
        }
        items = mergeActivityItems(items, page.items);
        facets = page.facets;
        after = page.nextAfterSeq;
        cursor = after;
        if (!page.hasMore) return;
      }
      await load(key);
    } catch {
      // The next committed event retries from the same cursor.
    } finally {
      liveBusy = false;
    }
  }

  function openRun(item: ActivityItem): void {
    if (!item.runId) return;
    const sub = daemon.state.subThreads.find((candidate) => candidate.projectId === item.projectId && candidate.workflowId === item.runId);
    if (!sub) {
      replayRun = item.runId;
      return;
    }
    daemon.selectProject(item.projectId);
    ui.dockTab = sub.id;
    ui.setDockPanel("threads");
    ui.setDockMode("open");
    ui.closeView();
  }

  function openDiff(checkpointId: string): void {
    ui.openCheckpoint(checkpointId);
  }

  async function openPr(item: ActivityItem): Promise<void> {
    const url = item.link?.url;
    if (!url || !/^https:\/\//i.test(url)) return;
    try {
      await openExternal(url);
    } catch {
      failed = true;
    }
  }

  function openDecision(id: string): void {
    ui.focusDecision = id;
    ui.openRight("lawh");
  }

  $effect(() => {
    const key = filterKey;
    if (!project?.id) return;
    untrack(() => void load(key));
  });

  $effect(() => {
    const latest = daemon.state.lastSeq;
    const at = cursor;
    const key = filterKey;
    if (!daemon.isLive || loadedKey !== key || compareActivitySeq(latest, at) <= 0) return;
    untrack(() => {
      if (!liveBusy) void refreshLive(key);
    });
  });
</script>

{#if !project}
  <div class="grid h-full place-items-center p-6 text-sm text-muted">{i18n.t("activity.noProject")}</div>
{:else if replayRun}
  <ActivityReplay projectId={project.id} runId={replayRun} onClose={() => (replayRun = null)} />
{:else}
  <div class="mx-auto flex min-h-full w-full max-w-5xl flex-col p-5" data-testid="activity-view">
    <div class="shrink-0 rounded-xl border border-line bg-surface p-3">
      <div class="flex flex-wrap items-end gap-3">
        <label class="grid min-w-40 flex-1 gap-1 text-xs text-muted">
          <span>{i18n.t("activity.filterRun")}</span>
          <select class="h-8 rounded-control border border-border bg-bg px-2 text-xs text-fg" bind:value={runFilter} aria-label={i18n.t("activity.filterRun")} data-testid="activity-run-filter">
            <option value="">{i18n.t("activity.allRuns")}</option>
            {#each facets.runs as run (run.id)}
              <option value={run.id}>{requestFacetLabel(run.label)}</option>
            {/each}
          </select>
        </label>
        <label class="grid min-w-36 flex-1 gap-1 text-xs text-muted">
          <span>{i18n.t("activity.filterAgent")}</span>
          <select class="h-8 rounded-control border border-border bg-bg px-2 text-xs text-fg" bind:value={agentFilter} aria-label={i18n.t("activity.filterAgent")} data-testid="activity-agent-filter">
            <option value="">{i18n.t("activity.allAgents")}</option>
            {#each facets.agents as agent (agent.id)}
              <option value={agent.id}>{agent.label}</option>
            {/each}
          </select>
        </label>
        <label class="grid min-w-32 gap-1 text-xs text-muted">
          <span>{i18n.t("activity.filterKind")}</span>
          <select class="h-8 rounded-control border border-border bg-bg px-2 text-xs text-fg" bind:value={kindFilter} aria-label={i18n.t("activity.filterKind")} data-testid="activity-kind-filter">
            <option value="all">{i18n.t("activity.allKinds")}</option>
            <option value="decisions">{i18n.t("activity.decisions")}</option>
            <option value="approvals">{i18n.t("activity.approvals")}</option>
            <option value="changes">{i18n.t("activity.changes")}</option>
            <option value="errors">{i18n.t("activity.errors")}</option>
          </select>
        </label>
        <button type="button" class="btn btn-sm h-8" onclick={() => void load()} disabled={loading} aria-label={i18n.t("activity.refresh")}><Icon name="refresh" size={13} />{i18n.t("activity.refresh")}</button>
      </div>
      <div class="mt-3 flex flex-wrap items-center gap-3 border-t border-line pt-3">
        <label class="flex cursor-pointer items-center gap-2 text-xs text-fg">
          <input type="checkbox" class="size-4 accent-accent" bind:checked={onlyTamma} data-testid="activity-tamma-filter" />
          {i18n.t("activity.onlyTamma")}
        </label>
        {#if daemon.isLive}<span class="ms-auto flex items-center gap-1.5 text-2xs text-ok"><span class="size-1.5 rounded-full bg-current"></span>{i18n.t("activity.live")}</span>{/if}
      </div>
    </div>

    {#if failed}<p class="mt-3 rounded-lg border border-danger/30 bg-danger/8 px-3 py-2 text-xs text-danger" role="alert">{i18n.t("activity.loadError")}</p>{/if}

    {#if loading}
      <p class="py-16 text-center text-sm text-muted">{i18n.t("activity.loading")}</p>
    {:else if items.length === 0}
      <div class="flex flex-col items-center gap-2 py-16 text-center">
        <Icon name="activity" size={30} class="text-faint" />
        <h2 class="text-sm font-semibold">{hasFilters ? i18n.t("activity.emptyFilter") : i18n.t("activity.emptyTitle")}</h2>
        {#if !hasFilters}<p class="max-w-sm text-xs leading-5 text-muted">{i18n.t("activity.emptyBody")}</p>{/if}
      </div>
    {:else}
      <ol class="relative mt-5 space-y-2 pb-2" aria-label={i18n.t("view.activity.title")} data-testid="activity-list">
        {#each items as item (item.id)}
          <li>
            <article class="group rounded-xl border border-line bg-surface px-3 py-3 transition-colors hover:border-border-strong" data-activity-id={item.id}>
              <div class="flex items-start gap-3">
                {#if item.doneStamp}
                  <TamStamp size={32} animate={false} interactive={false} />
                {:else}
                  <span class="grid size-8 shrink-0 place-items-center rounded-lg bg-raised {item.category === 'error' ? 'text-danger' : item.category === 'decision' || item.category === 'approval' ? 'text-warn' : 'text-muted'}"><Icon name={icon(item)} size={15} /></span>
                {/if}
                <div class="min-w-0 flex-1">
                  <button type="button" class="flex w-full items-start gap-2 text-start" onclick={() => (expanded[item.id] = !expanded[item.id])} aria-expanded={expanded[item.id] === true}>
                    <span class="min-w-0 flex-1 text-[13px] font-medium leading-5">{activityTitle(item.title)}</span>
                    <Icon name={expanded[item.id] ? "chevronUp" : "chevronDown"} size={13} class="mt-0.5 text-faint" />
                  </button>
                  <div class="mt-1 flex flex-wrap items-center gap-x-2 text-2xs text-faint">
                    <time datetime={item.at}>{time(item.at)}</time>
                    {#if item.agentLabel}<span>· {item.agentLabel}</span>{/if}
                    {#if item.tammaDecided}<span class="chip !h-4 border-accent/25 text-accent">{item.decision?.answeredBy ?? "Tamma"}</span>{/if}
                  </div>
                  {#if item.detail}<p class="mt-2 text-xs leading-5 text-muted">{item.detail}</p>{/if}

                  {#if expanded[item.id]}
                    <div class="mt-3 border-t border-line pt-3" data-testid="activity-details">
                      {#if item.decision}
                        <dl class="grid gap-x-5 gap-y-3 text-xs sm:grid-cols-2">
                          <div><dt class="text-faint">{i18n.t("activity.action")}</dt><dd class="mt-0.5 font-medium">{activityActionLabel(item.decision.action)}</dd></div>
                          {#if item.decision.shape}<div class="sm:col-span-2"><dt class="text-faint">{i18n.t("activity.shape")}</dt><dd class="mt-0.5 font-mono" dir="ltr">{item.decision.shape}</dd></div>{/if}
                          {#if item.decision.scope}<div><dt class="text-faint">{i18n.t("activity.scope")}</dt><dd class="mt-0.5" dir="ltr">{item.decision.scope}</dd></div>{/if}
                          {#if item.decision.cost}<div><dt class="text-faint">{i18n.t("activity.cost")}</dt><dd class="mt-0.5" dir="ltr">{item.decision.cost}</dd></div>{/if}
                          {#if item.decision.parts.length}<div class="sm:col-span-2"><dt class="text-faint">{i18n.t("activity.parts")}</dt><dd class="mt-0.5"><ul class="font-mono" dir="ltr">
                            {#each item.decision.parts as part, i (i)}
                              <li>{part}</li>
                            {/each}
                          </ul></dd></div>{/if}
                          <div><dt class="text-faint">{i18n.t("activity.answeredBy")}</dt><dd class="mt-0.5">{item.decision.answeredBy}</dd></div>
                          <div><dt class="text-faint">{i18n.t("activity.actionLevel")}</dt><dd class="mt-0.5">{item.decision.actionLevel === 101 ? i18n.t("activity.alwaysAsk") : item.decision.actionLevel}</dd></div>
                          <div><dt class="text-faint">{i18n.t("activity.automationLevel")}</dt><dd class="mt-0.5">{item.decision.automationLevel}</dd></div>
                          <div><dt class="text-faint">{i18n.t("activity.choice")}</dt><dd class="mt-0.5">{item.decision.choice ?? "—"}</dd></div>
                          <div><dt class="text-faint">{i18n.t("activity.outcome")}</dt><dd class="mt-0.5">{item.decision.outcome}</dd></div>
                          <div class="sm:col-span-2"><dt class="text-faint">{i18n.t("activity.reason")}</dt><dd class="mt-0.5 leading-5">{item.decision.reason}</dd></div>
                        </dl>
                      {/if}
                      <div class="mt-3 flex flex-wrap gap-2">
                        {#if item.runId}
                          <button type="button" class="btn btn-sm" onclick={() => openRun(item)}><Icon name="play" size={12} />{i18n.t("activity.openRun")}</button>
                          <button type="button" class="btn btn-sm" onclick={() => (replayRun = item.runId)}><Icon name="rotateCcw" size={12} />{i18n.t("activity.replay")}</button>
                        {/if}
                        {#if item.link?.kind === "diff" && item.link.checkpointId}
                          <button type="button" class="btn btn-sm" onclick={() => openDiff(item.link!.checkpointId!)}><Icon name="fileDiff" size={12} />{i18n.t("activity.openDiff")}</button>
                        {/if}
                        {#if item.link?.kind === "pr" && item.link.url && /^https:\/\//i.test(item.link.url)}
                          <button type="button" class="btn btn-sm" onclick={() => void openPr(item)}><Icon name="pr" size={12} />{i18n.t("activity.openPr")}</button>
                        {/if}
                        {#if item.decision && daemon.state.decisions.some((decision) => decision.id === item.decision!.id)}
                          <button type="button" class="btn btn-sm" onclick={() => openDecision(item.decision!.id)}><Icon name="vote" size={12} />{i18n.t("activity.openDecision")}</button>
                        {/if}
                      </div>
                    </div>
                  {/if}
                </div>
              </div>
            </article>
          </li>
        {/each}
      </ol>
      {#if hasMore}
        <button type="button" class="btn btn-sm my-3 self-center" disabled={olderLoading || !olderCursor} onclick={() => void loadOlder()} data-testid="activity-load-older">{olderLoading ? i18n.t("activity.loading") : i18n.t("activity.loadOlder")}</button>
      {/if}
    {/if}
  </div>
{/if}
