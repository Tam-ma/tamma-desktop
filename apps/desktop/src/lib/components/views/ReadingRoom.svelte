<!--
  Reading Room (D5-3 + D6-3 + D6-5): every Lawh decision across projects,
  pinned first, then pending. Snoozed cards collapse into a strip ("3
  snoozed, next wake 16:02") and archived cards hide behind a toggle — but
  neither ever changes the pending-decision badge. The selected decision's
  published page renders in the real `@tamma/lawh-viewer` sandbox frame, with
  trusted controls outside it.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { reversible } from "../../reversible/actions.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import ApprovalCard from "../canvas/ApprovalCard.svelte";
  import PendingChatQuestions from "../canvas/PendingChatQuestions.svelte";
  import DecisionCard from "../lawh/DecisionCard.svelte";
  import LawhFrame from "../lawh/LawhFrame.svelte";
  import Icon from "../primitives/Icon.svelte";

  let filter = $state<"pending" | "decided" | "all">("pending");
  let showSnoozed = $state(false);
  let showArchived = $state(false);
  let now = $state(Date.now());
  $effect(() => {
    const id = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(id);
  });
  $effect(() => {
    if (daemon.connection.phase === "connected") {
      void daemon.refreshDecisions().catch(() => {});
      void daemon.refreshTasks().catch(() => {});
    }
  });

  const inFilter = $derived(daemon.state.decisions.filter((d) => filter === "all" || d.status === filter));
  const snoozed = $derived(inFilter.filter((d) => !reversible.flagsOf(d.id).archived && reversible.isSnoozed(d.id, now)));
  const archived = $derived(inFilter.filter((d) => reversible.flagsOf(d.id).archived));
  const decisions = $derived(
    inFilter
      .filter((d) => !reversible.isHidden(d.id, now))
      .slice()
      .sort((a, b) => {
        const pa = reversible.flagsOf(a.id).pinned ? 0 : 1;
        const pb = reversible.flagsOf(b.id).pinned ? 0 : 1;
        if (pa !== pb) return pa - pb;
        return a.status === b.status ? b.at - a.at : a.status === "pending" ? -1 : 1;
      }),
  );
  const nextWake = $derived(snoozed.reduce<number | null>((m, d) => {
    const u = reversible.flagsOf(d.id).snoozedUntil;
    return u !== null && (m === null || u < m) ? u : m;
  }, null));
  const pendingApprovals = $derived(daemon.approvals);
  const showApprovals = $derived(filter !== "decided" && pendingApprovals.length > 0);
  const showQuestions = $derived(filter !== "decided" && daemon.pendingQuestions.length > 0);
  const decided = $derived(daemon.state.decisions.length - daemon.pendingDecisions.length);
  const counts = $derived({ pending: daemon.pendingCount, decided, all: daemon.pendingCount + decided });
  const hiddenCount = $derived(snoozed.length + archived.length);
  const FILTERS = [
    { id: "pending", key: "reading.filter.pending" },
    { id: "decided", key: "reading.filter.decided" },
    { id: "all", key: "reading.filter.all" },
  ] as const;
  const selected = $derived(daemon.state.decisions.find((d) => d.id === ui.focusDecision) ?? decisions[0] ?? null);
</script>

<div class="mx-auto flex max-w-3xl flex-col gap-4 p-5" data-testid="reading-room">
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface p-0.5" role="group" aria-label={i18n.t("reading.filterLabel")}>
      {#each FILTERS as f (f.id)}
        <button type="button" class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {filter === f.id ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={filter === f.id} onclick={() => (filter = f.id)}>
          {i18n.t(f.key)}<span class="font-mono text-2xs text-muted">{counts[f.id]}</span>
        </button>
      {/each}
    </div>
    <button type="button" class="btn btn-sm btn-ghost ms-auto" onclick={() => ui.openRight("lawh")}><Icon name="panelRight" size={14} />{i18n.t("reading.openRight")}</button>
  </div>

  {#if daemon.decisionNotice}
    <div
      class="flex items-start justify-between gap-2 rounded-lg border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-ink"
      role="status"
      data-testid="decision-notice"
    >
      <span>{daemon.decisionNotice}</span>
      <button
        type="button"
        class="btn btn-sm btn-ghost !h-6 shrink-0 px-2 text-2xs"
        onclick={() => daemon.dismissDecisionNotice()}
      >
        {i18n.t("common.close")}
      </button>
    </div>
  {/if}

  {#if selected && (selected.contentUrl || (selected.source !== "task" && !selected.id.startsWith("task-") && !selected.documentBody && !selected.documentId))}
    <div class="card p-3" data-testid="reading-content">
      <p class="mb-2 flex items-center gap-2 text-xs font-medium"><Icon name="book" size={13} class="text-faint" />{selected.title}</p>
      <LawhFrame contentUrl={selected.contentUrl} title={selected.title} />
    </div>
  {/if}

  {#if snoozed.length}
    <button type="button" class="flex items-center gap-2 rounded-lg border border-dashed border-line px-3 py-2 text-xs text-muted hover:bg-surface-2" aria-expanded={showSnoozed} onclick={() => (showSnoozed = !showSnoozed)} data-testid="snoozed-strip">
      <Icon name="clock" size={13} />{i18n.t("reading.snoozedStrip", { count: snoozed.length, time: nextWake ? i18n.time(nextWake) : "—" })}
      <span class="ms-auto text-2xs">{i18n.t("reading.badgeStays")}</span>
    </button>
    {#if showSnoozed}
      {#each snoozed as d (d.id)}
<DecisionCard decision={d} />{/each}
    {/if}
  {/if}

  {#if showQuestions}
    <PendingChatQuestions />
  {/if}

  {#if showApprovals}
    <section class="flex flex-col gap-2" aria-label={i18n.t("reading.approvalsHeading")} data-testid="reading-approvals">
      {#each pendingApprovals as approval (approval.turnId + "/" + approval.requestId)}
        {@const proj = daemon.state.projects.find((p) => p.id === approval.projectId) ?? null}
        <ApprovalCard
          {approval}
          now={daemon.approvalTime}
          projectName={proj?.name ?? null}
          projectRoot={proj?.repoPath ?? null}
          projectId={approval.projectId || null}
          onResolved={() => {
            daemon.approvals = daemon.approvals.filter(
              (a) => a.turnId !== approval.turnId || a.requestId !== approval.requestId,
            );
          }}
        />
      {/each}
    </section>
  {/if}

  {#if decisions.length}
    {#each decisions as d (d.id)}
      <DecisionCard decision={d} highlighted={ui.focusDecision === d.id} />
    {/each}
  {:else if !showApprovals && !showQuestions}
    <section class="card flex flex-col items-center gap-2 p-10 text-center text-sm text-muted" aria-labelledby="reading-empty-title" data-testid="reading-empty">
      <Icon name="inbox" size={28} class="text-faint" />
      <h2 id="reading-empty-title" class="text-sm font-semibold text-fg">{filter === "pending" ? i18n.t("reading.emptyPendingTitle") : i18n.t("reading.emptyTitle")}</h2>
      <p>{filter === "pending" ? i18n.t("reading.emptyPending", { count: hiddenCount }) : i18n.t("reading.emptyBody")}</p>
      {#if filter !== "all"}
        <button type="button" class="btn btn-sm" onclick={() => (filter = "all")}>{i18n.t("reading.emptyCta")}</button>
      {/if}
    </section>
  {/if}

  {#if archived.length}
    <button type="button" class="btn btn-sm btn-ghost self-center" aria-expanded={showArchived} onclick={() => (showArchived = !showArchived)}>{i18n.t("reading.archived", { count: archived.length })}</button>
    {#if showArchived}
      {#each archived as d (d.id)}
<DecisionCard decision={d} />{/each}
    {/if}
  {/if}
</div>
