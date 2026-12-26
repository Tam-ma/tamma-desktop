<!--
  A debug or test-first coding run in its thread. Debugging: the stage, the evidence and the
  reproduction, the hypotheses with their status, each experiment's prediction and result, the
  root-cause document and the fix. Coding: the stage, the test counts the runner measured, the
  checks, and the hand-off to debugging. A wait shows Tamma's questions and the choices it
  offers; a commit that needs approval (or was denied) shows as an approval card. Answers go to
  tammad only.
-->
<script lang="ts">
  import GitPrograms from "../settings/GitPrograms.svelte";
  import { GIT_PROGRAMS_CODE } from "../../settings/git-programs.svelte";
  import { guidanceFor } from "../../brain/tamma-ai";
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import { en, type MessageKey } from "../../i18n/catalog.en";
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  import {
    CODING_SESSION_STAGES,
    CODING_STAGES,
    DEBUG_STAGES,
    MAX_DEVRUN_ANSWER,
    NO_DOCUMENTS,
    devruns,
    keyDocuments,
    type CodingSummary,
    type DevChoice,
    type DevDetail,
    type DevRun,
  } from "../../devruns/devruns.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { run }: { run: DevRun } = $props();

  function checkLabel(id: string): string {
    const key = `devruns.check.${id}`;
    return i18n.t(Object.hasOwn(en, key) ? key as MessageKey : "notDone.check.other");
  }

  const uid = $props.id();
  const detail = $derived<DevDetail | null>(devruns.details[run.runId] ?? null);
  const active = $derived(run.status === "active");
  const wait = $derived(active && run.waitingForYou ? run.wait : null);
  const offers = $derived(new Set(wait?.options ?? []));
  const stages = $derived<readonly string[]>(
    run.kind === "debug"
      ? DEBUG_STAGES
      : run.stage === "tdd" || run.coding?.singleSession
        ? CODING_SESSION_STAGES
        : CODING_STAGES,
  );
  const docs = $derived(detail ? keyDocuments(detail) : NO_DOCUMENTS);
  const approval = $derived(run.outcomeCode === "action_needs_approval" || run.outcomeCode === "action_denied" ? run.outcomeCode : null);
  const handoffs = $derived(detail?.children ?? []);
  /** Debugging is under way (the run waits on it, or a hand-off still works), or it is done. */
  const debugging = $derived(run.waitingFor === "debug" || handoffs.some((c) => c.status === "active"));
  /** A revision whose red was accepted with no new tests: the existing tests check it. Not
   * when the count is unknown (`null`) or red's result was refused. */
  const keptTests = $derived(run.coding?.revision === true && run.coding.testsWritten === 0 && !run.coding.redRefused);
  /** Only a much weaker model was left for the step: Tamma holds it rather than hand it over. */
  const weaker = $derived(active && run.lastErrorCode === "weaker_model_only");
  /** The step's prompt fits no available model's context window: no wait makes it fit. */
  const tooBig = $derived(active && run.lastErrorCode === "context_too_small");
  /** No account can run the step and none waits on a reset: the detail says why for each. */
  const gitPrograms = $derived(active && run.lastErrorCode === GIT_PROGRAMS_CODE);
  const noAccount = $derived(active && run.lastErrorCode === "provider_turn.no_ready_provider");
  const updateRequired = $derived(active && guidanceFor(run.lastErrorCode) === "updateRequired");
  const notAvailable = $derived(active && guidanceFor(run.lastErrorCode) === "notAvailable");
  /** The last turn's outcome is unknown and it may have changed the workspace, only a weaker
   * model was left, the prompt fits no window, or no account can run it: Tamma holds the step until the person runs it
   * again. It never retries alone. */
  const held = $derived(weaker || tooBig || noAccount || (active && run.lastErrorCode === "DEVRUN.AGENT.RECONCILE_REQUIRED"));
  let section = $state<HTMLElement | null>(null);

  let answers = $state<Record<string, string>>({});
  let note = $state("");
  let sending = $state<string | null>(null);
  /** A finite deadline passed; refresh to check server status, but never lock out late answers. */
  let expired = $state(false);

  $effect(() => {
    const raw = wait?.expiresAtMs ?? null;
    const at = raw !== null && raw > 0 ? raw : null;
    expired = at !== null && at <= Date.now();
    if (at === null || expired) return;
    const t = setTimeout(() => {
      expired = true;
      void devruns.refresh();
    }, Math.min(at - Date.now(), 2_147_000_000));
    return () => clearTimeout(t);
  });
  const locked = $derived(sending !== null);

  async function continueRun(): Promise<void> {
    if (sending) return;
    sending = "continue";
    try {
      await devruns.continueRun(run);
    } finally {
      sending = null;
    }
  }

  async function runAgain(): Promise<void> {
    sending = "retry";
    try {
      await devruns.retry(run.runId);
    } finally {
      sending = null;
    }
  }

  // A new wait (or another run) starts with empty answers.
  let lastWait = "";
  $effect(() => {
    const id = `${run.runId}:${wait?.waitId ?? ""}`;
    if (id !== lastWait) {
      lastWait = id;
      answers = {};
      note = "";
    }
  });

  // Read the run's details again whenever it moves on.
  let loaded = "";
  $effect(() => {
    const key = `${run.runId}:${run.stage}:${run.status}:${run.wait?.waitId ?? ""}:${run.updatedAtMs}`;
    if (key !== loaded) {
      loaded = key;
      void devruns.load(run.runId);
    }
  });

  // Opened from the sidebar: bring this card into view.
  $effect(() => {
    if (devruns.focusRun === run.runId && section) {
      section.scrollIntoView?.({ block: "nearest" });
      devruns.focusRun = null;
    }
  });

  function stageName(stage: string): string {
    return i18n.t(`devruns.stage.${run.kind}.${stage}` as MessageKey);
  }

  const name = $derived(i18n.t(run.kind === "debug" ? "devruns.name.debug" : "devruns.name.coding"));

  const status = $derived.by(() => {
    if (!active) {
      const ended = ["completed", "cancelled", "escalated"].includes(run.status) ? run.status : "halted";
      return i18n.t(`devruns.status.${run.kind}.${ended}` as MessageKey);
    }
    if (run.waitingFor === "debug") return i18n.t("devruns.status.handedOff");
    if (updateRequired) return i18n.t("devruns.status.updateRequired", { name });
    if (notAvailable) return i18n.t("devruns.status.notAvailable", { name });
    if (wait) {
      const reason = wait.reasonCode;
      if (reason === "not_reproduced" || reason === "no_root_cause") return i18n.t(`devruns.status.${reason}` as MessageKey);
      if (reason === "repeating" || reason === "retries_exhausted" || reason === "same_result_after_answer" || reason === "cannot_run_commands" || reason === "missing_tool") return i18n.t(`devruns.status.${reason}` as MessageKey, { name });
      return i18n.t("devruns.status.questions", { name });
    }
    return i18n.t("devruns.status.working", { name, stage: stageName(run.stage) });
  });

  async function send(choice: DevChoice): Promise<void> {
    if (sending) return;
    sending = choice;
    try {
      await devruns.respond(run, choice, {
        answers: Object.entries(answers).map(([questionId, answer]) => ({ questionId, answer })),
        note,
      });
    } finally {
      sending = null;
    }
  }

  const canAnswer = $derived(Object.values(answers).some((a) => a.trim().length > 0) || note.trim().length > 0);
  const stageIndex = $derived(stages.indexOf(run.stage));

  function yesNo(v: boolean | null): string {
    if (v === null) return i18n.t("devruns.unknown");
    return i18n.t(v ? "devruns.yes" : "devruns.no");
  }

  /** A pass or a failure only for a run Tamma saw end; otherwise that the tests did not run. */
  function testsStatus(v: boolean | null, ran: boolean | null): string {
    if (ran === false) return i18n.t("devruns.didNotRun");
    return yesNo(v);
  }

  /**
   * What Tamma measured with the run's lint command: a pass or a failure, or that it did not
   * run. "Not configured" for a run that has no lint command at all: the command is fixed when
   * the run starts, so that holds whether the run is still going, ended, or was stopped.
   */
  function lintStatus(c: CodingSummary): string {
    if (c.lintCommand === null) return i18n.t("devruns.notConfigured");
    return testsStatus(c.lintPassed, c.lintRan);
  }

  function hypothesisStatus(status: string): string {
    return i18n.t(`devruns.hypothesis.${status === "confirmed" || status === "ruled_out" || status === "inconclusive" ? status : "untested"}` as MessageKey);
  }

  const CHOICE_KEYS: Record<Exclude<DevChoice, "answer">, MessageKey> = {
    proceed: "devruns.choice.proceed",
    more_info: "devruns.choice.more_info",
    no_repro: "devruns.choice.no_repro",
    escalate: "devruns.choice.escalate",
    retry: "devruns.choice.retry",
    abort: "devruns.choice.abort",
    known_issue: "devruns.choice.known_issue",
    known_issue_fix_next: "devruns.choice.known_issue_fix_next",
    tech_debt: "devruns.choice.tech_debt",
    tech_debt_fix_next: "devruns.choice.tech_debt_fix_next",
    restore_red_tests: "devruns.choice.restore_red_tests",
    approve_red_edit: "devruns.choice.approve_red_edit",
    back_to_coding: "devruns.choice.back_to_coding",
    approve: "devruns.choice.approve",
    skip: "devruns.choice.skip",
    accept: "devruns.choice.accept",
    revise: "devruns.choice.revise",
  };
  /** Only a question that also offers "Don't file it" is about filing an issue. */
  function choiceKey(choice: Exclude<DevChoice, "answer">): MessageKey {
    return choice === "approve" && !offers.has("skip") ? "devruns.choice.approve_action" : CHOICE_KEYS[choice];
  }
  /** Choices that carry the person's words: guidance, the reason a test change is right, or a direction for coding. */
  const NEEDS_NOTE: ReadonlySet<DevChoice> = new Set(["more_info", "approve_red_edit", "back_to_coding"]);
  const extraChoices = $derived((Object.keys(CHOICE_KEYS) as Exclude<DevChoice, "answer">[]).filter((c) => offers.has(c)));
</script>

<section bind:this={section} class="my-1.5 rounded-lg border border-accent/40 bg-surface-2 px-3 py-2 text-xs" aria-labelledby="{uid}-status" data-testid="devrun-card" data-run={run.runId} data-kind={run.kind}>
  <div class="flex min-w-0 items-center gap-2">
    <Icon name={run.kind === "debug" ? "target" : "code"} size={13} class="shrink-0 text-accent" />
    <p id="{uid}-status" class="min-w-0 flex-1 font-medium" role="status" data-testid="devrun-status">{status}</p>
    {#if active}
      <button type="button" class="btn btn-sm" aria-label={i18n.t("devruns.cancelLabel", { name })} disabled={sending !== null} onclick={() => void devruns.cancel(run.runId)} data-testid="devrun-cancel">{i18n.t("devruns.cancel")}</button>
    {:else}
      <button type="button" class="btn btn-sm" aria-label={i18n.t("devruns.dismissLabel", { name })} onclick={() => devruns.dismiss(run.runId)} data-testid="devrun-dismiss">{i18n.t("devruns.dismiss")}</button>
    {/if}
  </div>
  {#if updateRequired}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="status" data-testid="devrun-update-required">
      <p>{i18n.t("tammaAi.guide.updateRequiredWaiting")}</p>
      <div class="mt-1.5 flex flex-wrap gap-1.5">
        <button type="button" class="btn btn-sm btn-primary" data-testid="devrun-update-button" onclick={() => { ui.showSettings("updates"); void updates.check(); }}>{i18n.t("tammaAi.guide.updateButton")}</button>
        <button type="button" class="btn btn-sm" disabled={sending !== null} data-testid="devrun-continue-button" onclick={() => void continueRun()}>{i18n.t("completion.nextStep.continue")}</button>
      </div>
    </div>
  {:else if notAvailable}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="status" data-testid="devrun-not-available">
      <p>{i18n.t("tammaAi.guide.notAvailable")}</p>
      <button type="button" class="btn btn-sm mt-1.5" disabled={sending !== null} data-testid="devrun-continue-button" onclick={() => void continueRun()}>{i18n.t("completion.nextStep.continue")}</button>
    </div>
  {:else if held}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="group" aria-labelledby="{uid}-held" data-testid="devrun-held">
      <p id="{uid}-held" class="font-medium">{i18n.t(weaker ? "devruns.weaker.title" : tooBig ? "devruns.contextTooSmall.title" : noAccount ? "devruns.noAccount.title" : "devruns.held.title")}</p>
      <p class="mt-1 text-muted">{i18n.t(weaker ? "devruns.weaker.body" : tooBig ? "devruns.contextTooSmall.body" : noAccount ? "devruns.noAccount.body" : "devruns.held.body")}</p>
      {#if (tooBig || noAccount) && run.lastError}<p class="mt-1 text-2xs text-faint break-words whitespace-pre-line" data-testid="devrun-held-detail">{run.lastError}</p>{/if}
      <button type="button" class="btn btn-sm mt-1.5" disabled={sending !== null} onclick={() => void runAgain()} data-testid="devrun-run-again">{i18n.t("devruns.held.runAgain")}</button>
    </div>
  {:else if gitPrograms}
    <p class="mt-1 font-medium" data-testid="devrun-git-programs">{i18n.t("gitPrograms.stopped")}</p>
    <GitPrograms projectId={run.projectId} notice />
    <button type="button" class="btn btn-sm mt-1.5" disabled={sending !== null} onclick={() => void runAgain()} data-testid="devrun-run-again">{i18n.t("devruns.held.runAgain")}</button>
  {:else if run.lastError && active}
    <p class="mt-1 text-2xs text-faint" data-testid="devrun-retrying">{i18n.t("devruns.status.error", { message: run.lastError })}</p>
  {/if}
  {#if run.fileIssueFailure}
    <p class="mt-1 text-2xs text-warn" data-testid="devrun-file-issue-failed">{i18n.t(`devruns.fileIssueFailed.${run.fileIssueFailure}` as MessageKey)}</p>
  {/if}

  <ol class="mt-1.5 flex flex-wrap gap-1" aria-label={i18n.t("devruns.stagesLabel", { name })} data-testid="devrun-stages">
    {#each stages as stage, i (stage)}
      <li
        class="rounded-full border px-1.5 py-px text-2xs {stage === run.stage && active ? 'border-accent text-accent' : i < stageIndex || !active ? 'border-line text-muted' : 'border-line text-faint'}"
        aria-current={stage === run.stage && active ? "step" : undefined}
        data-testid="devrun-stage"
        data-stage={stage}
      >{stageName(stage)}</li>
    {/each}
  </ol>

  {#if approval}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="group" aria-labelledby="{uid}-approval" data-testid="devrun-approval" data-code={approval}>
      <p id="{uid}-approval" class="font-medium">{i18n.t(approval === "action_denied" ? "devruns.approval.deniedTitle" : "devruns.approval.neededTitle")}</p>
      <p class="mt-1 text-muted">{i18n.t(approval === "action_denied" ? "devruns.approval.deniedBody" : "devruns.approval.neededBody")}</p>
    </div>
  {/if}

  {#if run.kind === "debug" && run.debug}
    <dl class="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-2xs" data-testid="devrun-debug-summary">
      <dt class="text-muted">{i18n.t("devruns.debug.reproduced")}</dt>
      <dd data-testid="devrun-reproduced">{yesNo(run.debug.reproduced)}</dd>
      <dt class="text-muted">{i18n.t("devruns.debug.round")}</dt>
      <dd class="tabular-nums">{Math.max(1, run.round)}</dd>
      {#if run.debug.matchesRootCause !== null}
        <dt class="text-muted">{i18n.t("devruns.debug.matches")}</dt>
        <dd data-testid="devrun-matches">{yesNo(run.debug.matchesRootCause)}</dd>
      {/if}
    </dl>
    {#if run.debug.masking.length}
      <p class="mt-1 text-2xs text-warn" role="alert" data-testid="devrun-masking">{i18n.t("devruns.debug.masking")}</p>
    {/if}
  {/if}

  {#if run.kind === "coding" && run.coding}
    <dl class="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-2xs" data-testid="devrun-coding-summary">
      <dt class="text-muted">{i18n.t("devruns.coding.testsWritten")}</dt>
      {#if keptTests}
        <dd data-testid="devrun-tests-written" data-kept="true">{i18n.t("devruns.coding.keptExistingTests")}</dd>
      {:else}
        <dd class="tabular-nums" data-testid="devrun-tests-written">{run.coding.testsWritten ?? "—"}</dd>
        <dt class="text-muted">{i18n.t("devruns.coding.testsFailed")}</dt>
        <dd class="tabular-nums" data-testid="devrun-tests-failed">{run.coding.testsFailed ?? "—"}</dd>
      {/if}
      <dt class="text-muted">{i18n.t("devruns.coding.testsPassed")}</dt>
      <dd data-testid="devrun-tests-passed">{testsStatus(run.coding.testsPassed, run.coding.testsRan)}</dd>
      <dt class="text-muted">{i18n.t("devruns.coding.lintPassed")}</dt>
      <dd data-testid="devrun-lint-passed">
        {lintStatus(run.coding)}{#if run.coding.lintCommand}<span class="text-muted"> · <code dir="ltr" data-testid="devrun-lint-command">{run.coding.lintCommand}</code></span>{/if}
      </dd>
    </dl>
    {#if run.coding.revision && !keptTests && run.coding.testsWritten !== null && run.coding.testsFailed !== null && run.coding.testsFailed < run.coding.testsWritten}
      <p class="mt-1 text-2xs text-faint" data-testid="devrun-revision-hint">{i18n.t("devruns.coding.revisionTestsPass")}</p>
    {/if}
    {#if run.stage === "red" && run.coding.redRefused}
      <p class="mt-1 text-2xs text-warn" role="status" data-testid="devrun-red-refused" data-code={run.coding.redRefused}>
        {i18n.t("devruns.coding.redRefusedTitle")}: {i18n.t(`devruns.coding.redRefused.${run.coding.redRefused}`)}
        <span class="text-muted">{i18n.t(wait ? "devruns.coding.redRefusedAsked" : "devruns.coding.redRefusedHint")}</span>
      </p>
    {/if}
  {/if}

  {#if (run.debug?.checks.length ?? 0) + (run.coding?.checks.length ?? 0) > 0}
    <details class="mt-1.5" data-testid="devrun-checks">
      <summary class="cursor-pointer text-2xs text-muted" aria-label={i18n.t("devruns.checks")} data-testid="devrun-checks-toggle">{i18n.t("devruns.checks")}</summary>
      <ul class="mt-1 space-y-px text-2xs">
        {#each [...(run.debug?.checks ?? []), ...(run.coding?.checks ?? [])] as c, i (`${c.stage}:${c.id}:${i}`)}
          <li data-testid="devrun-check" data-status={c.status}>{stages.includes(c.stage) ? `${stageName(c.stage)} · ` : ""}{checkLabel(c.id)} · {checkLabel(c.status === "n/a" ? "not_applicable" : c.status)}</li>
        {/each}
      </ul>
    </details>
  {/if}

  {#if run.kind === "coding" && (handoffs.length || run.waitingFor === "debug")}
    <div class="mt-2" data-testid="devrun-handoff">
      <h3 class="font-medium">{i18n.t("devruns.handoff.title")}</h3>
      <p class="text-2xs text-faint" data-testid="devrun-handoff-hint" data-reason={run.coding?.handoffFailure ?? "other"}>
        {i18n.t(debugging ? "devruns.handoff.hint" : "devruns.handoff.hintDone", { reason: i18n.t(`devruns.handoff.reason.${run.coding?.handoffFailure ?? "other"}` as MessageKey) })}
      </p>
      <ul class="mt-1 space-y-px text-2xs">
        {#each handoffs as child (child.runId)}
          <li data-testid="devrun-handoff-run" data-run={child.runId}>
            <button type="button" class="text-start text-accent underline-offset-2 hover:underline" aria-label={i18n.t("devruns.handoff.openLabel")} onclick={() => devruns.reveal(child)} data-testid="devrun-handoff-open">
              {child.status === "active" ? i18n.t("devruns.status.working", { name: i18n.t("devruns.name.debug"), stage: i18n.t(`devruns.stage.debug.${child.stage}` as MessageKey) }) : i18n.t(`devruns.status.debug.${["completed", "cancelled", "escalated"].includes(child.status) ? child.status : "halted"}` as MessageKey)}
            </button>
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if docs.evidence}
    <details class="mt-2" data-testid="devrun-evidence">
      <summary class="cursor-pointer font-medium" aria-label={i18n.t("devruns.evidence")} data-testid="devrun-evidence-toggle">{i18n.t("devruns.evidence")}</summary>
      <pre class="mt-1 max-h-60 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-sans text-xs text-fg select-text">{docs.evidence.body}</pre>
    </details>
  {/if}
  {#if docs.regression}
    <details class="mt-1.5" data-testid="devrun-reproduction">
      <summary class="cursor-pointer font-medium" aria-label={i18n.t("devruns.reproduction")} data-testid="devrun-reproduction-toggle">{i18n.t("devruns.reproduction")}</summary>
      <pre class="mt-1 max-h-60 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-mono text-2xs text-fg select-text">{docs.regression.body}</pre>
    </details>
  {/if}

  {#if detail && detail.hypotheses.length}
    <h3 class="mt-2 font-medium">{i18n.t("devruns.hypotheses")}</h3>
    <ol class="mt-1 space-y-1.5" data-testid="devrun-hypotheses">
      {#each detail.hypotheses as h (`${h.round}:${h.id}`)}
        <li class="rounded-control border border-line px-2 py-1" data-testid="devrun-hypothesis" data-status={h.status}>
          <p class="flex items-start gap-2">
            <span class="min-w-0 flex-1 whitespace-pre-wrap break-words select-text">{h.text}</span>
            <span class="shrink-0 rounded-full border border-line px-1.5 text-2xs {h.status === 'confirmed' ? 'text-success' : h.status === 'ruled_out' ? 'text-faint' : 'text-muted'}">{hypothesisStatus(h.status)}</span>
          </p>
          {#if h.evidenceFor}<p class="mt-0.5 text-2xs text-muted">{i18n.t("devruns.evidenceFor", { text: h.evidenceFor })}</p>{/if}
          {#if h.evidenceAgainst}<p class="text-2xs text-muted">{i18n.t("devruns.evidenceAgainst", { text: h.evidenceAgainst })}</p>{/if}
        </li>
      {/each}
    </ol>
  {/if}

  {#if detail && detail.experiments.length}
    <h3 class="mt-2 font-medium">{i18n.t("devruns.experiments")}</h3>
    <ol class="mt-1 space-y-1" data-testid="devrun-experiments">
      {#each detail.experiments as e, i (`${e.round}:${e.hypothesisId}:${i}`)}
        <li class="text-2xs" data-testid="devrun-experiment" data-result={e.result}>
          <p class="whitespace-pre-wrap break-words select-text">{i18n.t("devruns.prediction", { text: e.prediction })}</p>
          <p class="text-muted">{i18n.t("devruns.result", { result: hypothesisStatus(e.result) })}</p>
          {#if e.evidence}<p class="whitespace-pre-wrap break-words text-muted select-text">{i18n.t("devruns.observed", { text: e.evidence })}</p>{/if}
        </li>
      {/each}
    </ol>
  {/if}

  {#if docs.rootCause}
    <details class="mt-2" open={run.stage === "root_cause_review" || !active} data-testid="devrun-root-cause">
      <summary class="cursor-pointer font-medium" aria-label={i18n.t("devruns.rootCause")} data-testid="devrun-root-cause-toggle">{i18n.t("devruns.rootCause")}</summary>
      <pre class="mt-1 max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-sans text-xs text-fg select-text">{docs.rootCause.body}</pre>
    </details>
  {/if}
  {#if docs.fix}
    <details class="mt-1.5" data-testid="devrun-fix">
      <summary class="cursor-pointer font-medium" aria-label={i18n.t("devruns.fix")} data-testid="devrun-fix-toggle">{i18n.t("devruns.fix")}</summary>
      <pre class="mt-1 max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-mono text-2xs text-fg select-text">{docs.fix.body}</pre>
    </details>
  {/if}

  {#if wait}
    {#if expired}
      <p class="mt-2 text-2xs text-warn" role="status" data-testid="devrun-expired">{i18n.t("devruns.expired")}</p>
    {/if}
    {#if !wait.questions.length && wait.question}
      <p class="mt-2 whitespace-pre-wrap break-words text-fg" data-testid="devrun-wait-question">{wait.question}</p>
    {/if}
    {#if wait.questions.length}
      <h3 class="mt-2 font-medium">{i18n.t("devruns.questions.title")}</h3>
      <ol class="mt-1.5 space-y-2">
        {#each wait.questions as q, i (q.id)}
          <li data-testid="devrun-question" data-question={q.id}>
            <label class="block whitespace-pre-wrap break-words text-fg" for="{uid}-q{i}">{q.text}</label>
            {#if q.options.length}
              <div class="mt-1 flex flex-wrap gap-1" role="group" aria-label={i18n.t("devruns.answerLabel", { question: q.text })}>
                {#each q.options as option (option)}
                  <button type="button" class="btn btn-sm" aria-pressed={answers[q.id] === option} aria-label={i18n.t("devruns.suggestedLabel", { option })} onclick={() => (answers = { ...answers, [q.id]: option })} data-testid="devrun-suggested" data-option={option}>{option}</button>
                {/each}
              </div>
            {/if}
            <textarea {...plainText}
              id="{uid}-q{i}"
              class="field mt-1 min-h-10 w-full text-xs"
              aria-label={i18n.t("devruns.answerLabel", { question: q.text })}
              maxlength={MAX_DEVRUN_ANSWER}
              value={answers[q.id] ?? ""}
              oninput={(e) => (answers = { ...answers, [q.id]: (e.currentTarget as HTMLTextAreaElement).value })}
              disabled={locked}
              data-testid="devrun-answer"
            ></textarea>
          </li>
        {/each}
      </ol>
    {/if}
    <label class="mt-2 block text-2xs text-muted" for="{uid}-note">{i18n.t(wait.questions.length ? "devruns.note" : "devruns.moreInfo")}</label>
    <textarea {...plainText} id="{uid}-note" class="field mt-1 min-h-10 w-full text-xs" maxlength={MAX_DEVRUN_ANSWER} bind:value={note} disabled={locked} data-testid="devrun-note"></textarea>
    <div class="mt-2 flex flex-wrap items-center gap-2">
      {#if offers.has("answer") || wait.questions.length}
        <button type="button" class="btn btn-sm btn-primary" disabled={locked || !canAnswer} onclick={() => void send("answer")} data-testid="devrun-send">{sending === "answer" ? i18n.t("devruns.sending") : i18n.t("devruns.send")}</button>
      {/if}
      {#each extraChoices as choice (choice)}
        <button type="button" class="btn btn-sm" disabled={locked || (NEEDS_NOTE.has(choice) && note.trim().length === 0)} onclick={() => void send(choice)} data-testid="devrun-choice" data-choice={choice}>{sending === choice ? i18n.t("devruns.sending") : i18n.t(choiceKey(choice))}</button>
      {/each}
    </div>
  {/if}

  {#if devruns.error}<p class="mt-1 text-danger" role="alert">{devruns.error}</p>{/if}
</section>
