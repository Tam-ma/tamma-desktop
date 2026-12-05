<script lang="ts">
  import { untrack } from "svelte";
  import { daemon } from "../stores/daemon.svelte";
  import { i18n } from "../i18n/i18n.svelte";
  import { activityActionLabel, activityTitle, normalizeReplayState, normalizeReplaySteps, type ActivityItem, type ReplayState } from "./model";
  import { formatStatusLabel } from "../workflows/completion";
  import Icon from "../components/primitives/Icon.svelte";
  import TamStamp from "../components/primitives/TamStamp.svelte";

  let { projectId, runId, onClose }: { projectId: string; runId: string; onClose: () => void } = $props();
  let steps = $state<ActivityItem[]>([]);
  let index = $state(0);
  let historical = $state<ReplayState | null>(null);
  let truncated = $state(false);
  let loading = $state(true);
  let stateLoading = $state(false);
  let failed = $state(false);
  let loadGeneration = 0;
  let stateGeneration = 0;
  const current = $derived(steps[index] ?? null);
  // The daemon's legacy replay label "Stopped" represents a cancellation event.
  const progress = $derived(historical?.run
    ? formatStatusLabel(historical.run.status === "Stopped" ? "cancelled" : historical.run.status)
    : "");
  const time = (at: string) => new Date(at).toLocaleString();

  async function showState(seq: string): Promise<void> {
    const generation = ++stateGeneration;
    historical = null;
    stateLoading = true;
    try {
      const raw = await daemon.call({ op: "activity_replay_state", project_id: projectId, run_id: runId, seq });
      if (generation !== stateGeneration) return;
      historical = normalizeReplayState(raw);
    } catch {
      if (generation === stateGeneration) historical = null;
    } finally {
      if (generation === stateGeneration) stateLoading = false;
    }
  }

  async function load(): Promise<void> {
    const generation = ++loadGeneration;
    loading = true;
    failed = false;
    try {
      const raw = await daemon.call({ op: "activity_replay", project_id: projectId, run_id: runId });
      if (generation !== loadGeneration) return;
      const page = normalizeReplaySteps(raw);
      steps = page.steps;
      truncated = page.truncated;
      index = 0;
      if (steps[0]) await showState(steps[0].seq);
    } catch {
      if (generation === loadGeneration) failed = true;
    } finally {
      if (generation === loadGeneration) loading = false;
    }
  }

  function go(next: number): void {
    if (next < 0 || next >= steps.length || next === index) return;
    index = next;
    const step = steps[index];
    if (step) void showState(step.seq);
  }

  $effect(() => {
    projectId;
    runId;
    untrack(() => void load());
  });
</script>

<section class="mx-auto flex w-full max-w-4xl flex-col gap-4 p-5" aria-label={i18n.t("activity.replayTitle")} data-testid="activity-replay">
  <div class="flex items-start gap-3 border-b border-line pb-4">
    <span class="grid size-9 shrink-0 place-items-center rounded-lg bg-raised text-accent"><Icon name="rotateCcw" size={17} /></span>
    <div class="min-w-0 flex-1">
      <h2 class="text-base font-semibold">{i18n.t("activity.replayTitle")}</h2>
      <p class="mt-1 text-xs text-muted">{i18n.t("activity.replayReadOnly")}</p>
    </div>
    <button type="button" class="btn btn-sm" onclick={onClose} aria-label={i18n.t("activity.closeReplay")}><Icon name="x" size={13} />{i18n.t("common.close")}</button>
  </div>

  {#if loading}
    <p class="py-12 text-center text-sm text-muted">{i18n.t("activity.loading")}</p>
  {:else if failed}
    <div class="rounded-lg border border-danger/30 bg-danger/8 p-4 text-sm text-danger" role="alert">{i18n.t("activity.loadError")}</div>
  {:else if !current}
    <p class="py-12 text-center text-sm text-muted">{i18n.t("activity.replayEmpty")}</p>
  {:else}
    {#if truncated}<p class="text-xs text-warn">{i18n.t("activity.replayTruncated", { count: steps.length })}</p>{/if}
    <div class="flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={index === 0} onclick={() => go(index - 1)} aria-label={i18n.t("activity.previous")}><Icon name="arrowLeft" size={13} class="rtl:-scale-x-100" />{i18n.t("common.previous")}</button>
      <span class="text-xs font-medium text-muted tabular-nums" data-testid="replay-position">{i18n.t("activity.stepCount", { current: index + 1, count: steps.length })}</span>
      <button type="button" class="btn btn-sm" disabled={index >= steps.length - 1} onclick={() => go(index + 1)} aria-label={i18n.t("activity.next")}>{i18n.t("common.next")}<Icon name="arrowRight" size={13} class="rtl:-scale-x-100" /></button>
      {#if historical?.run}<span class="chip ms-auto">{progress}</span>{/if}
    </div>

    <article class="card p-5" data-testid="replay-step">
      <div class="flex items-start gap-3">
        {#if current.doneStamp}<TamStamp size={32} animate={false} interactive={false} />{:else}<span class="grid size-9 shrink-0 place-items-center rounded-lg bg-raised"><Icon name={current.category === "error" ? "alert" : current.category === "decision" || current.category === "approval" ? "vote" : "activity"} size={17} /></span>{/if}
        <div class="min-w-0 flex-1">
          <p class="text-sm font-semibold">{activityTitle(current.title)}</p>
          <p class="mt-1 text-xs text-muted">{time(current.at)}{current.agentLabel ? ` · ${current.agentLabel}` : ""}</p>
          {#if current.detail}<p class="mt-3 text-[13px] leading-6 text-muted">{current.detail}</p>{/if}
          {#if current.decision}
            <dl class="mt-4 grid gap-x-5 gap-y-2 border-t border-line pt-4 text-xs sm:grid-cols-2">
              <div><dt class="text-faint">{i18n.t("activity.action")}</dt><dd class="mt-0.5">{activityActionLabel(current.decision.action)}</dd></div>
              <div><dt class="text-faint">{i18n.t("activity.answeredBy")}</dt><dd class="mt-0.5">{current.decision.answeredBy}</dd></div>
              <div><dt class="text-faint">{i18n.t("activity.choice")}</dt><dd class="mt-0.5">{current.decision.choice ?? current.decision.outcome}</dd></div>
              <div><dt class="text-faint">{i18n.t("activity.reason")}</dt><dd class="mt-0.5">{current.decision.reason}</dd></div>
            </dl>
          {/if}
        </div>
      </div>
    </article>

    <div class="rounded-lg border border-line bg-surface px-4 py-3 text-xs text-muted" aria-live="polite">
      {#if stateLoading}
        {i18n.t("activity.loading")}
      {:else if historical?.run}
        <span class="font-medium text-fg">{progress}</span>{historical.run.stage ? ` · ${historical.run.stage}` : ""}
      {:else}
        {i18n.t("activity.replayUnavailable")}
      {/if}
    </div>
  {/if}
</section>
