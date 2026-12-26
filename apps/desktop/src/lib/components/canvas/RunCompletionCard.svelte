<!--
  Final run card for `WORKFLOW.COMPLETION.CHECKED`.

  - `all_done`: shows the golden "تمّ" stamp, summary, and the checklist of
    asked items ("You asked for: ...").
  - `not_finished` (or partly finished): never shows the stamp; shows
    "Not finished: <reason>", the plan tasks still open by name, and a button
    for `next_step.label`.
  - `ready_to_merge`: the work is on its `tamma/` branch because the base is
    checked out in the person's checkout and Tamma could not fast-forward it
    (the checkout is not clean, not on the base, or not a fast-forward; the
    message says which); shows
    the message, the git command with a copy button, and "Check again" once
    they have merged.
  - Both: the run's tokens and API-equivalent cost (all turns, Tamma's own
    included) with a per-role breakdown, from `provider.usage.totals`, and
    "How the time went" (`workflow.timing`): per phase and step, the waits,
    repairs and delays, and each turn's agent, account and model.
-->
<script lang="ts">
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { CompletionNextStep, RunCompletionItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
  import { ui } from "../../stores/ui.svelte";
  import {
    baseCompletionSummary,
    completionAwaitsPerson,
    completionCannotCheckHereItems,
    completionReadyToMerge,
    isAskedItemCannotCheckHere,
    isCompletionAllDone,
    isCompletionDoneWithOutsideChecks,
    localizedNextStepLabel,
    notFinishedReason,
  } from "../../workflows/completion";
  import { plainCompletionSummary } from "../../workflows/not-done";
  import { missingToolFromMessage } from "../../tools/install-links";
  import Icon from "../primitives/Icon.svelte";
  import MergeCommand from "./MergeCommand.svelte";
  import TamStamp from "../primitives/TamStamp.svelte";
  import GitPrograms from "../settings/GitPrograms.svelte";
  import { GIT_PROGRAMS_CODE } from "../../settings/git-programs.svelte";
  import RunCostLine from "./RunCostLine.svelte";
  import RunTimingPanel from "./RunTimingPanel.svelte";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";

  let {
    completion: source,
    onNextStep = undefined,
  }: {
    completion: RunCompletionItem;
    onNextStep?: (step: CompletionNextStep) => void | Promise<void>;
  } = $props();

  const completion = $derived({
    ...source,
    summary: plainCompletionSummary(source.summary, source.checks),
  });
  const allDone = $derived(isCompletionAllDone(completion));
  const doneWithOutsideChecks = $derived(isCompletionDoneWithOutsideChecks(completion));
  const ready = $derived(completionReadyToMerge(completion));
  const reason = $derived(notFinishedReason(completion));
  const gitPrograms = $derived(completion.checks.some((c) => c.code === GIT_PROGRAMS_CODE));
  // A run that waits on the person carries the warning border, like other notices, and its step.
  // Once the run moved on, the step is gone; merge work keeps its "Check again".
  const awaitsPerson = $derived(completionAwaitsPerson(completion));
  const missingTool = $derived(!allDone && !doneWithOutsideChecks && !ready ? missingToolFromMessage(reason) : null);
  // The plan tasks still open, by name (the asked items are listed below with their state).
  const openTasks = $derived(completion.checks.find((c) => c.id === "tasks" && !c.ok)?.open ?? []);
  const cannotCheckHereItems = $derived(completionCannotCheckHereItems(completion));
  const cardSummary = $derived(
    cannotCheckHereItems.length > 0 ? baseCompletionSummary(completion.summary) : completion.summary,
  );
  const checkedAskedItems = $derived(
    completion.askedItems.filter((entry) => !isAskedItemCannotCheckHere(entry)),
  );
  const askedLine = $derived(
    checkedAskedItems
      .map((entry) => (entry.done ? `${entry.text} ✓` : `${entry.text} ○`))
      .join(" · "),
  );
  const cannotCheckHereLine = $derived(
    cannotCheckHereItems
      .map((entry) =>
        entry.dependency
          ? `${entry.text} (${entry.dependency}: ${entry.reason})`
          : `${entry.text} (${entry.reason})`,
      )
      .join(" · "),
  );

  /** Nested repositories that hold the run back, by name: only this local read has them. */
  let nested = $state<{ project: string | null; checkout: string | null } | null>(null);
  /** Work that could not land, or that landed and may have left its checkout behind. */
  const mayHoldBack = $derived(Boolean(ready) || completion.checks.some((c) => c.id === "landed" && c.ok));
  $effect(() => {
    const workflowId = source.workflowId;
    void source.at;
    nested = null;
    if (!mayHoldBack) return;
    let current = true;
    void (async () => {
      const name = (v: unknown) => (typeof v === "string" && v ? v : null);
      try {
        const raw = await daemon.call({ op: "workflow_nested_changes", workflow_id: workflowId });
        const reply = (raw ?? {}) as { project?: unknown; checkout?: unknown };
        if (current) nested = { project: name(reply.project), checkout: name(reply.checkout) };
      } catch {
        // The card still gives the reason, without the names.
      }
    })();
    return () => {
      current = false;
    };
  });

  let busy = $state(false);
  let actionError = $state<string | null>(null);

  async function handleNextStep(): Promise<void> {
    const step = completion.nextStep;
    if (!step || busy) return;
    busy = true;
    actionError = null;
    try {
      if (onNextStep) {
        await onNextStep(step);
        return;
      }
      if (step.action === "merge_branch") {
        await daemon.call({ op: "workflow_resume", workflow_id: completion.workflowId, wait: false });
        return;
      }
      if (step.action === "rerun_tests") {
        await daemon.call({
          op: "workflow_resume",
          workflow_id: completion.workflowId,
          force_retest: true,
          wait: false,
        });
        return;
      }
      if (step.action === "answer_decision") {
        const pending =
          daemon.pendingDecisions.find((d) => d.workflowId === completion.workflowId) ??
          daemon.pendingDecisions.find((d) => completion.projectId && d.projectId === completion.projectId) ??
          daemon.pendingDecisions[0];
        if (pending) ui.openDecision(pending.id);
        else ui.openRight("lawh");
        return;
      }
      if (step.action === "address_review" || step.action === "continue") {
        const pendingNotDone = daemon.pendingDecisions.find(
          (d) =>
            d.notDone &&
            d.workflowId === completion.workflowId &&
            (!completion.projectId || d.projectId === completion.projectId) &&
            d.lawhStatus !== "withdrawn",
        );
        if (pendingNotDone) {
          if (pendingNotDone.severity === "always_escalate") {
            ui.openDecision(pendingNotDone.id);
            return;
          }
          const result = await daemon.answerDecision(pendingNotDone.id, "request_revision");
          if (result.state !== "committed") {
            actionError = result.reason ?? i18n.t("completion.nextStepError");
          }
          return;
        }
      }
      if (completion.projectId && daemon.state.activeProjectId !== completion.projectId) {
        daemon.selectProject(completion.projectId);
      }
      await daemon.sendOrc(step.label, crypto.randomUUID());
    } catch (cause) {
      if (rolesPrompt.handle(cause, completion.projectId ?? undefined)) return;
      actionError = i18n.t("completion.nextStepError");
    } finally {
      busy = false;
    }
  }
</script>

<article
  class="rounded-card border bg-surface px-4 py-3.5 text-xs {awaitsPerson ? 'border-warn/40' : 'border-line'}"
  data-testid="run-completion-card"
  data-verdict={allDone ? "all_done" : doneWithOutsideChecks ? "done_with_outside_checks" : ready ? "ready_to_merge" : "not_finished"}
  data-workflow-id={completion.workflowId}
>
  <div class="flex items-start gap-3">
    {#if allDone}
      <TamStamp size={44} />
    {:else if doneWithOutsideChecks}
      <Icon name="check" size={16} class="mt-0.5 shrink-0 text-accent" />
    {:else if ready}
      <Icon name="merge" size={16} class="mt-0.5 shrink-0 text-accent" />
    {:else}
      <Icon name="alert" size={16} class="mt-0.5 shrink-0 text-warn" />
    {/if}

    <div class="flex min-w-0 flex-1 flex-col gap-1.5">
      {#if allDone}
        {#if completion.summary}
          <p class="text-[13px] font-semibold text-fg" data-testid="completion-summary">
            {completion.summary}
          </p>
        {/if}
      {:else if doneWithOutsideChecks}
        <p class="text-[13px] font-semibold text-fg" data-testid="completion-done-outside-checks">
          {i18n.t("completion.doneWithOutsideChecks")}
        </p>
        {#if cardSummary}
          <p class="text-muted" data-testid="completion-summary">{cardSummary}</p>
        {/if}
      {:else if ready}
        <p class="text-[13px] font-semibold text-fg" data-testid="completion-ready-to-merge">
          {i18n.t("completion.readyToMerge")}
        </p>
        <MergeCommand message={ready.message || completion.summary} command={ready.command} />
      {:else}
        <p class="text-[13px] font-semibold text-fg" data-testid="completion-not-finished">
          {i18n.t("completion.notFinished", { reason: gitPrograms ? i18n.t("gitPrograms.stopped") : reason })}
        </p>
        {#if gitPrograms && completion.projectId}<GitPrograms projectId={completion.projectId} notice />{/if}
        {#if missingTool}
          <ToolInstallHelp tool={missingTool} compact />
        {/if}
        {#if completion.summary && completion.summary !== reason && !gitPrograms}
          <p class="text-muted" data-testid="completion-summary">{completion.summary}</p>
        {/if}
        {#if openTasks.length > 0}
          <p class="text-muted" data-testid="completion-open-tasks">
            {i18n.t("completion.openTasks", { tasks: openTasks.join(" · ") })}
          </p>
        {/if}
      {/if}

      {#if nested?.project}
        <p class="text-muted" dir="auto" data-testid="completion-nested-project">
          {i18n.t("completion.nestedProject", { names: isolate(nested.project) })}
        </p>
      {/if}
      {#if nested?.checkout}
        <p class="text-muted" dir="auto" data-testid="completion-nested-checkout">
          {i18n.t("completion.nestedCheckout", { names: isolate(nested.checkout) })}
        </p>
      {/if}

      {#if checkedAskedItems.length > 0}
        <p class="text-muted" data-testid="completion-asked-items">
          {i18n.t("completion.askedFor")} {askedLine}
        </p>
      {/if}

      {#if cannotCheckHereItems.length > 0}
        <p class="text-muted" data-testid="completion-cannot-check-here">
          {i18n.t("completion.cannotCheckHereLabel")} {cannotCheckHereLine}
        </p>
      {/if}

      <RunCostLine runId={completion.workflowId} />
      <RunTimingPanel runId={completion.workflowId} />

      {#if completion.nextStep && (ready || awaitsPerson)}
        <div class="mt-1 flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={busy}
            onclick={() => void handleNextStep()}
            data-testid="completion-next-step"
            data-action={completion.nextStep.action}
          >
            {localizedNextStepLabel(completion.nextStep)}
          </button>
          {#if actionError}
            <span class="text-2xs text-danger" role="alert">{actionError}</span>
          {/if}
        </div>
      {/if}
    </div>
  </div>
</article>
