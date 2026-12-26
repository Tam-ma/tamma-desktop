<!--
  The requirements stage of a thread's work request: a status line ("Gathering requirements —
  waiting for your answers, round 2") with Cancel, Tamma's questions as answer cards with
  suggested answers, the requirements document to approve or change, and, for a chat message
  Tamma held, "Answer to the open questions, or a new request?" (or, when it may reply to what
  Tamma asked in chat, "Is this your reply to Tamma…?"). Answers go to tammad only.
-->
<script lang="ts">
  import { guidanceFor } from "../../brain/tamma-ai";
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  import {
    MAX_REQUIREMENTS_ANSWER,
    requirements,
    type HeldRoute,
    type RequirementsDetail,
    type RequirementsRun,
  } from "../../requirements/requirements.svelte";
  import Icon from "../primitives/Icon.svelte";
  import MarkdownText from "../primitives/MarkdownText.svelte";

  let { run }: { run: RequirementsRun } = $props();

  const uid = $props.id();
  const detail = $derived<RequirementsDetail | null>(requirements.details[run.runId] ?? null);
  const wait = $derived(run.waitingForYou ? run.wait : null);
  const asking = $derived(wait !== null && wait.kind === "question");
  const approving = $derived(wait !== null && wait.kind === "plan_decision");
  const offers = $derived(new Set(wait?.options.map((o) => o.id) ?? []));
  const held = $derived(detail?.heldMessages ?? []);
  const active = $derived(run.status === "active");
  const updateRequired = $derived(active && guidanceFor(run.lastErrorCode) === "updateRequired");
  const notAvailable = $derived(active && guidanceFor(run.lastErrorCode) === "notAvailable");
  // The document on screen is the one this approval is about (a change rewrites it).
  const documentReady = $derived(approving && wait !== null && detail?.wait?.waitId === wait.waitId && !!detail.document);
  let section = $state<HTMLElement | null>(null);
  let routing = $state<string | null>(null);

  let answers = $state<Record<string, string>>({});
  let activeStep = $state(0);
  let note = $state("");
  let change = $state("");
  let changing = $state(false);
  let sending = $state<string | null>(null);
  let submittedQa = $state<{ key: string; question: string; answer: string; byPerson: boolean }[]>([]);
  let submittedNote = $state<string | null>(null);

  let lastRunId = "";
  $effect(() => {
    if (run.runId !== lastRunId) {
      lastRunId = run.runId;
      submittedQa = [];
      submittedNote = null;
    }
  });

  // A new wait (or another run) starts with empty answers.
  let lastWait = "";
  $effect(() => {
    const id = `${run.runId}:${wait?.waitId ?? ""}`;
    if (id !== lastWait) {
      lastWait = id;
      answers = {};
      activeStep = 0;
      note = "";
      change = "";
      changing = false;
    }
  });

  const waitQuestions = $derived(wait?.questions ?? []);
  const multiStep = $derived(waitQuestions.length > 1);
  const clampedStep = $derived(
    waitQuestions.length > 0 ? Math.min(Math.max(0, activeStep), waitQuestions.length - 1) : 0,
  );
  const currentQuestion = $derived(waitQuestions[clampedStep] ?? null);
  const isFirstStep = $derived(clampedStep === 0);
  const isLastStep = $derived(waitQuestions.length <= 1 || clampedStep === waitQuestions.length - 1);

  function goToStep(index: number): void {
    if (index < 0 || index >= waitQuestions.length) return;
    activeStep = index;
  }

  function onStepTabKeydown(e: KeyboardEvent, index: number): void {
    const rtl = typeof document !== "undefined" && document.documentElement.dir === "rtl";
    const nextKey = rtl ? "ArrowLeft" : "ArrowRight";
    const prevKey = rtl ? "ArrowRight" : "ArrowLeft";
    let target: number | null = null;
    if (e.key === nextKey) target = (index + 1) % waitQuestions.length;
    else if (e.key === prevKey) target = (index - 1 + waitQuestions.length) % waitQuestions.length;
    else if (e.key === "Home") target = 0;
    else if (e.key === "End") target = waitQuestions.length - 1;
    if (target === null) return;
    e.preventDefault();
    goToStep(target);
    const el = typeof document !== "undefined" ? document.getElementById(`${uid}-req-tab-${target}`) : null;
    el?.focus();
  }

  // Read the run's questions and document once per wait (and again when it moves on).
  let loaded = "";
  $effect(() => {
    const key = `${run.runId}:${run.wait?.waitId ?? ""}:${run.status}:${run.heldCount}`;
    if (key !== loaded) {
      loaded = key;
      void requirements.load(run.runId);
    }
  });

  // Opened from the sidebar: bring this card into view.
  $effect(() => {
    if (requirements.focusRun === run.runId && section) {
      section.scrollIntoView?.({ block: "nearest" });
      requirements.focusRun = null;
    }
  });

  // A held message that may reply to Tamma's open chat question says so, and offers to send
  // it to Tamma as that reply (also once the run ended); any other is an answer or a request.
  function heldTitle(tammaAsked: boolean): MessageKey {
    if (tammaAsked) return active ? "requirements.route.tammaTitle" : "requirements.route.tammaEndedTitle";
    return active ? "requirements.route.title" : "requirements.route.endedTitle";
  }
  function toTamma(tammaAsked: boolean): MessageKey {
    if (!tammaAsked) return "requirements.route.newRequest";
    return active ? "requirements.route.toTamma" : "requirements.route.sendAnswer";
  }
  function toTammaLabel(tammaAsked: boolean): MessageKey {
    if (!tammaAsked) return "requirements.route.newRequestLabel";
    return active ? "requirements.route.toTammaLabel" : "requirements.route.sendAnswerLabel";
  }

  async function route(messageId: string, to: HeldRoute): Promise<void> {
    if (routing) return;
    routing = messageId;
    try {
      await requirements.route(run.runId, messageId, to);
    } finally {
      routing = null;
    }
  }

  const status = $derived.by(() => {
    if (!active) return i18n.t(`requirements.status.ended.${run.status === "completed" || run.status === "cancelled" || run.status === "escalated" ? run.status : "halted"}` as MessageKey);
    if (updateRequired) return i18n.t("requirements.status.updateRequired");
    if (notAvailable) return i18n.t("requirements.status.notAvailable");
    if (run.waitingForYou && run.stage === "ask") return i18n.t("requirements.status.ask", { round: Math.max(1, run.round) });
    if (run.waitingForYou && run.stage === "approve") return i18n.t("requirements.status.approve");
    return i18n.t("requirements.status.working", { stage: i18n.t(`requirements.stage.${run.stage}` as MessageKey) });
  });

  async function continueRun(): Promise<void> {
    if (sending) return;
    sending = "continue";
    try {
      await requirements.continueRun(run);
    } finally {
      sending = null;
    }
  }

  async function send(choice: "answer" | "proceed" | "escalate" | "approve" | "change"): Promise<void> {
    sending = choice;
    const snapshotWait = wait;
    const snapshotAnswers = { ...answers };
    const snapshotNote = note.trim();
    try {
      await requirements.respond(run, choice, {
        answers: Object.entries(snapshotAnswers).map(([questionId, answer]) => ({ questionId, answer })),
        note: snapshotNote,
        change,
      });
      if (choice === "answer" && snapshotWait) {
        const pairs = snapshotWait.questions
          .map((q) => ({ key: `${snapshotWait.waitId}:${q.id}`, question: q.text, answer: (snapshotAnswers[q.id] ?? "").trim(), byPerson: true }))
          .filter((entry) => entry.answer.length > 0);
        if (pairs.length > 0) submittedQa = pairs;
        submittedNote = snapshotNote || null;
      }
    } finally {
      sending = null;
    }
  }

  const canAnswer = $derived(Object.values(answers).some((a) => a.trim().length > 0) || note.trim().length > 0);

  /** Answered Q&A rounds from daemon detail (falling back to local snapshot while refreshing). */
  const qaHistory = $derived.by(() => {
    const qMap = new Map<string, string>();
    for (const q of detail?.questions ?? []) qMap.set(q.id, q.text);
    for (const q of wait?.questions ?? []) qMap.set(q.id, q.text);
    const items: { key: string; question: string; answer: string; byPerson: boolean }[] = [];
    const notes: { key: string; text: string; byPerson: boolean }[] = [];
    for (const [i, round] of (detail?.answers ?? []).entries()) {
      // Tamma's rounds are its assumptions: never labelled as the person's answer.
      const who = round.byPerson ? "" : ":tamma";
      for (const ans of round.answers) {
        const trimmed = ans.answer.trim();
        if (!trimmed) continue;
        items.push({
          key: `r${round.round}:${i}:${ans.questionId}${who}`,
          question: qMap.get(ans.questionId) ?? ans.questionId,
          answer: trimmed,
          byPerson: round.byPerson,
        });
      }
      if (round.note && round.note.trim()) {
        notes.push({ key: `r${round.round}:${i}:note${who}`, text: round.note.trim(), byPerson: round.byPerson });
      }
    }
    if (items.length === 0 && notes.length === 0 && (submittedQa.length > 0 || submittedNote)) {
      return {
        items: submittedQa,
        notes: submittedNote ? [{ key: "local:note", text: submittedNote, byPerson: true }] : [],
      };
    }
    return { items, notes };
  });
</script>

<section bind:this={section} class="my-1.5 rounded-lg border border-accent/40 bg-surface-2 px-3 py-2 text-xs" aria-labelledby="{uid}-status" data-testid="requirements-card" data-run={run.runId}>
  <div class="flex min-w-0 items-center gap-2">
    <Icon name="tasks" size={13} class="shrink-0 text-accent" />
    <p id="{uid}-status" class="min-w-0 flex-1 font-medium" role="status" data-testid="requirements-status">{status}</p>
    {#if active}
      <button type="button" class="btn btn-sm" aria-label={i18n.t("requirements.cancelLabel")} disabled={sending !== null} onclick={() => void requirements.cancel(run.runId)} data-testid="requirements-cancel">{i18n.t("requirements.cancel")}</button>
    {/if}
  </div>
  {#if updateRequired}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="status" data-testid="requirements-update-required">
      <p>{i18n.t("tammaAi.guide.updateRequiredWaiting")}</p>
      <div class="mt-1.5 flex flex-wrap gap-1.5">
        <button type="button" class="btn btn-sm btn-primary" data-testid="requirements-update-button" onclick={() => { ui.showSettings("updates"); void updates.check(); }}>{i18n.t("tammaAi.guide.updateButton")}</button>
        <button type="button" class="btn btn-sm" disabled={sending !== null} data-testid="requirements-continue-button" onclick={() => void continueRun()}>{i18n.t("completion.nextStep.continue")}</button>
      </div>
    </div>
  {:else if notAvailable}
    <div class="mt-2 rounded-control border border-warn/60 px-2 py-1.5" role="status" data-testid="requirements-not-available">
      <p>{i18n.t("tammaAi.guide.notAvailable")}</p>
      <button type="button" class="btn btn-sm mt-1.5" disabled={sending !== null} data-testid="requirements-continue-button" onclick={() => void continueRun()}>{i18n.t("completion.nextStep.continue")}</button>
    </div>
  {:else if run.lastError && active}
    <p class="mt-1 text-2xs text-faint" data-testid="requirements-retrying">{i18n.t("requirements.status.error", { message: run.lastError })}</p>
  {:else if run.lastError && run.status === "halted"}
    <p class="mt-1 text-2xs text-faint" data-testid="requirements-stopped-why">{run.lastError}</p>
  {/if}

  {#if asking && wait}
    <div class="mt-2.5 flex items-center justify-between gap-2">
      <h3 class="font-medium">{i18n.t("requirements.questions.title")}</h3>
      {#if multiStep}
        <span class="text-2xs text-muted" data-testid="requirements-step-counter">
          {i18n.t("chat.question.stepOf", { current: clampedStep + 1, total: waitQuestions.length })}
        </span>
      {/if}
    </div>
    <p class="text-2xs text-faint">{i18n.t("requirements.questions.hint")}</p>
    {#if multiStep}
      <div
        class="mt-2 flex flex-wrap items-center gap-1.5"
        role="tablist"
        aria-label={i18n.t("requirements.questions.title")}
        data-testid="requirements-steps"
      >
        {#each waitQuestions as q, i (q.id)}
          {@const activeTab = i === clampedStep}
          {@const hasAnswer = (answers[q.id] ?? "").trim().length > 0}
          <button
            type="button"
            role="tab"
            id="{uid}-req-tab-{i}"
            tabindex={activeTab ? 0 : -1}
            aria-selected={activeTab}
            aria-controls="{uid}-req-panel"
            class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-2xs transition-colors {activeTab
              ? 'border-accent bg-accent/15 font-semibold text-fg'
              : hasAnswer
                ? 'border-ok/40 bg-ok/10 text-ok hover:border-ok'
                : 'border-line bg-surface text-muted hover:text-fg'}"
            disabled={sending !== null}
            onclick={() => goToStep(i)}
            onkeydown={(e) => onStepTabKeydown(e, i)}
            data-testid="requirements-step-tab"
            data-step={i}
            data-question={q.id}
            data-step-answered={hasAnswer ? "true" : "false"}
          >
            {#if hasAnswer}
              <Icon name="check" size={11} />
            {/if}
            <span>{i18n.t("chat.question.stepTab", { number: i + 1 })}</span>
          </button>
        {/each}
      </div>
    {/if}

    {#if currentQuestion}
      {@const q = currentQuestion}
      <div
        id="{uid}-req-panel"
        role={multiStep ? "tabpanel" : undefined}
        aria-labelledby={multiStep ? `${uid}-req-tab-${clampedStep}` : undefined}
        class="mt-2 rounded-md border border-line/70 bg-surface px-3 py-2.5"
        data-testid="requirements-question"
        data-question={q.id}
        data-step={clampedStep}
      >
        <div class="min-w-0">
          <MarkdownText class="text-xs leading-relaxed" text={q.text} />
        </div>
        {#if q.options.length}
          <div class="mt-2">
            <p class="mb-1 text-2xs font-medium text-muted">{i18n.t("chat.question.suggestedHeading")}</p>
            <div class="flex flex-wrap gap-1.5" role="group" aria-label={i18n.t("requirements.answerLabel", { question: q.text })}>
              {#each q.options as option (option)}
                {@const selected = answers[q.id] === option}
                <button
                  type="button"
                  class="btn btn-sm h-auto py-1 text-start whitespace-normal {selected ? 'border-accent bg-accent/15 font-medium text-fg' : ''}"
                  aria-pressed={selected}
                  aria-label={i18n.t("requirements.suggestedLabel", { option })}
                  onclick={() => (answers = { ...answers, [q.id]: option })}
                  data-testid="requirements-suggested"
                  data-option={option}
                >{option}</button>
              {/each}
            </div>
          </div>
        {/if}
        <textarea {...plainText}
          id="{uid}-q{clampedStep}"
          class="field mt-2 min-h-10 w-full text-xs"
          aria-label={i18n.t("requirements.answerLabel", { question: q.text })}
          placeholder={i18n.t(q.options.length ? "chat.question.openOrPickPlaceholder" : "chat.question.openPlaceholder")}
          maxlength={MAX_REQUIREMENTS_ANSWER}
          value={answers[q.id] ?? ""}
          oninput={(e) => (answers = { ...answers, [q.id]: (e.currentTarget as HTMLTextAreaElement).value })}
          disabled={sending !== null}
          data-testid="requirements-answer"
        ></textarea>
      </div>
    {/if}

    {#if isLastStep}
      <label class="mt-2.5 block text-2xs text-muted" for="{uid}-note">{i18n.t("requirements.note")}</label>
      <textarea {...plainText} id="{uid}-note" class="field mt-1 min-h-10 w-full text-xs" maxlength={MAX_REQUIREMENTS_ANSWER} bind:value={note} disabled={sending !== null} data-testid="requirements-note"></textarea>
    {/if}
    <div class="mt-2.5 flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2">
        {#if multiStep && !isFirstStep}
          <button type="button" class="btn btn-sm" disabled={sending !== null} onclick={() => goToStep(clampedStep - 1)} data-testid="requirements-back">
            <Icon name="arrowLeft" size={12} class="rtl:-scale-x-100" />{i18n.t("chat.question.back")}
          </button>
        {/if}
        {#if offers.has("proceed")}
          <button type="button" class="btn btn-sm" disabled={sending !== null} onclick={() => void send("proceed")} data-testid="requirements-proceed">{i18n.t("requirements.proceed")}</button>
        {/if}
        {#if offers.has("escalate")}
          <button type="button" class="btn btn-sm" disabled={sending !== null} onclick={() => void send("escalate")} data-testid="requirements-escalate">{i18n.t("requirements.escalate")}</button>
        {/if}
      </div>
      <div>
        {#if multiStep && !isLastStep}
          <button type="button" class="btn btn-sm btn-primary" disabled={sending !== null} onclick={() => goToStep(clampedStep + 1)} data-testid="requirements-next">
            {i18n.t("chat.question.next")}<Icon name="arrowRight" size={12} class="rtl:-scale-x-100" />
          </button>
        {:else}
          <button type="button" class="btn btn-sm btn-primary" disabled={sending !== null || !canAnswer} onclick={() => void send("answer")} data-testid="requirements-send">{sending === "answer" ? i18n.t("requirements.sending") : i18n.t("requirements.send")}</button>
        {/if}
      </div>
    </div>
  {/if}

  {#if qaHistory.items.length > 0 || qaHistory.notes.length > 0}
    <div class="mt-2.5 rounded-md border border-line/70 bg-surface px-3 py-2" data-testid="requirements-qa-history">
      <h4 class="text-2xs font-semibold text-muted">{i18n.t("requirements.qa.title")}</h4>
      {#if qaHistory.items.length > 0}
        <dl class="mt-1.5 space-y-2">
          {#each qaHistory.items as qa (qa.key)}
            <div class="rounded border border-line/50 bg-surface-2/60 px-2.5 py-2" data-testid="requirements-qa-item">
              <dt class="text-fg">
                <MarkdownText class="text-xs leading-relaxed" text={qa.question} />
              </dt>
              <dd class="mt-1.5 rounded border px-2.5 py-1.5 text-fg {qa.byPerson ? 'border-ok/30 bg-bubble/60' : 'border-warn/40 bg-surface-2'}" data-testid="requirements-qa-answer" data-by={qa.byPerson ? "person" : "tamma"}>
                <span class="block text-2xs font-medium text-muted">{i18n.t(qa.byPerson ? "requirements.qa.yourAnswer" : "requirements.qa.tammaAssumed")}</span>
                <MarkdownText class="mt-0.5 text-xs leading-relaxed" text={qa.answer} />
              </dd>
            </div>
          {/each}
        </dl>
      {/if}
      {#each qaHistory.notes as n (n.key)}
        <div class="mt-1.5 rounded border px-2.5 py-1.5 text-fg {n.byPerson ? 'border-ok/30 bg-bubble/60' : 'border-warn/40 bg-surface-2'}" data-testid="requirements-qa-note" data-by={n.byPerson ? "person" : "tamma"}>
          <span class="block text-2xs font-medium text-muted">{i18n.t(n.byPerson ? "requirements.qa.note" : "requirements.qa.tammaNote")}</span>
          <p class="mt-0.5 whitespace-pre-wrap break-words text-xs">{n.text}</p>
        </div>
      {/each}
    </div>
  {/if}

  {#if approving}
    <h3 class="mt-2 font-medium">{i18n.t("requirements.document.title")}</h3>
    <p class="text-2xs text-faint">{i18n.t("requirements.document.hint")}</p>
    {#if detail?.assumptionReason}
      <p class="mt-1 text-2xs text-warn" data-testid="requirements-assumed">{i18n.t("requirements.assumed")}</p>
    {/if}
    {#if (detail?.assumptions ?? []).length > 0}
      <div class="mt-1.5 rounded-md border border-warn/40 bg-surface px-3 py-2" data-testid="requirements-assumptions">
        <h4 class="text-2xs font-semibold text-muted">{i18n.t("requirements.assumptions.title")}</h4>
        <p class="text-2xs text-faint">{i18n.t("requirements.assumptions.hint")}</p>
        <ul class="mt-1.5 space-y-1.5">
          {#each detail?.assumptions ?? [] as a, i (i)}
            <li class="rounded border border-line/50 bg-surface-2/60 px-2.5 py-1.5" data-testid="requirements-assumption" data-keeps={a.keepsExisting === null ? "unknown" : String(a.keepsExisting)}>
              {#if a.about}
                <p class="text-2xs font-medium text-muted">{a.about}</p>
              {:else if a.from === "change"}
                <p class="text-2xs font-medium text-muted">{i18n.t("requirements.assumptions.change")}</p>
              {/if}
              <p class="mt-0.5 whitespace-pre-wrap break-words text-xs text-fg">{a.from === "unreadable" ? i18n.t("requirements.assumptions.unreadable") : a.chose}</p>
              {#if a.keepsExisting === false}
                <p class="mt-1 text-2xs font-medium text-warn" data-testid="requirements-assumption-changes">
                  {a.changes ? i18n.t("requirements.assumptions.changesExistingWhat", { changes: a.changes }) : i18n.t("requirements.assumptions.changesExisting")}
                </p>
              {:else if a.keepsExisting === null}
                <p class="mt-1 text-2xs text-warn" data-testid="requirements-assumption-unstated">{i18n.t("requirements.assumptions.mayChangeExisting")}</p>
              {/if}
              {#if a.why}
                <p class="mt-0.5 text-2xs text-faint">{i18n.t("requirements.assumptions.why", { why: a.why })}</p>
              {/if}
            </li>
          {/each}
        </ul>
        {#if (detail?.assumptionsNotShown ?? 0) > 0}
          <p class="mt-1 text-2xs text-faint" data-testid="requirements-assumptions-more">
            {detail?.assumptionsNotShown === 1
              ? i18n.t("requirements.assumptions.moreOne")
              : i18n.t("requirements.assumptions.more", { count: detail?.assumptionsNotShown ?? 0 })}
          </p>
        {/if}
      </div>
    {/if}
    {#if !documentReady}
      <p class="mt-1.5 text-2xs text-faint" role="status" data-testid="requirements-document-loading">{i18n.t("requirements.document.loading")}</p>
    {:else if detail?.document}
      <pre class="mt-1.5 max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-sans text-xs text-fg select-text" data-testid="requirements-document">{detail.document}</pre>
    {/if}
    {#if changing}
      <label class="mt-2 block text-2xs text-muted" for="{uid}-change">{i18n.t("requirements.changeLabel")}</label>
      <textarea {...plainText} id="{uid}-change" class="field mt-1 min-h-10 w-full text-xs" maxlength={MAX_REQUIREMENTS_ANSWER} bind:value={change} disabled={sending !== null} data-testid="requirements-change-text"></textarea>
    {/if}
    <div class="mt-2 flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm btn-primary" disabled={sending !== null || !documentReady} onclick={() => void send("approve")} data-testid="requirements-approve">{sending === "approve" ? i18n.t("requirements.sending") : i18n.t("requirements.approve")}</button>
      {#if changing}
        <button type="button" class="btn btn-sm" disabled={sending !== null || change.trim().length === 0} onclick={() => void send("change")} data-testid="requirements-send-change">{i18n.t("requirements.sendChange")}</button>
      {:else}
        <button type="button" class="btn btn-sm" disabled={sending !== null || !documentReady} onclick={() => (changing = true)} data-testid="requirements-change">{i18n.t("requirements.change")}</button>
      {/if}
    </div>
  {/if}

  {#each held as m (m.messageId)}
    {@const short = m.text.slice(0, 80)}
    <div class="mt-2 rounded-control border border-line px-2 py-1.5" role="group" aria-labelledby="{uid}-route-{m.messageId}" data-testid="requirements-route" data-message={m.messageId}>
      <p id="{uid}-route-{m.messageId}" class="font-medium">{i18n.t(heldTitle(m.tammaAsked))}</p>
      <p class="mt-1 line-clamp-3 whitespace-pre-wrap break-words text-muted select-text">{m.text}</p>
      <div class="mt-1.5 flex flex-wrap gap-2">
        {#if active}
          <button type="button" class="btn btn-sm btn-primary" aria-label={i18n.t(m.tammaAsked ? "requirements.route.answerQuestionsLabel" : "requirements.route.answerLabel", { message: short })} disabled={routing !== null} onclick={() => void route(m.messageId, "answer")} data-testid="requirements-route-answer">{i18n.t(m.tammaAsked ? "requirements.route.answerQuestions" : "requirements.route.answer")}</button>
        {/if}
        <!-- A new request and a reply to Tamma both go to a Tamma turn; only the words differ. -->
        <button type="button" class="btn btn-sm" class:btn-primary={m.tammaAsked && !active} aria-label={i18n.t(toTammaLabel(m.tammaAsked), { message: short })} disabled={routing !== null} onclick={() => void route(m.messageId, "new_request")} data-testid="requirements-route-new">{routing === m.messageId ? i18n.t("requirements.sending") : i18n.t(toTamma(m.tammaAsked))}</button>
        <button type="button" class="btn btn-sm btn-ghost" aria-label={i18n.t("requirements.route.dismissLabel", { message: short })} disabled={routing !== null} onclick={() => void route(m.messageId, "dismiss")} data-testid="requirements-route-dismiss">{i18n.t("requirements.route.dismiss")}</button>
      </div>
    </div>
  {/each}

  {#if requirements.error}<p class="mt-1 text-danger" role="alert" data-testid="requirements-error">{i18n.t(requirements.error)}</p>{/if}
</section>
