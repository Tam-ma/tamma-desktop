<!--
  The requirements stage of a thread's work request: a status line ("Gathering requirements —
  waiting for your answers, round 2") with Cancel, Tamma's questions as answer cards with
  suggested answers, the requirements document to approve or change, and, for a chat message
  Tamma held, "Answer to the open questions, or a new request?" (or, when it may reply to what
  Tamma asked in chat, "Is this your reply to Tamma…?"). Answers go to tammad only.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import {
    MAX_REQUIREMENTS_ANSWER,
    requirements,
    type HeldRoute,
    type RequirementsDetail,
    type RequirementsRun,
  } from "../../requirements/requirements.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { run }: { run: RequirementsRun } = $props();

  const uid = $props.id();
  const detail = $derived<RequirementsDetail | null>(requirements.details[run.runId] ?? null);
  const wait = $derived(run.waitingForYou ? run.wait : null);
  const asking = $derived(wait !== null && wait.kind === "question");
  const approving = $derived(wait !== null && wait.kind === "plan_decision");
  const offers = $derived(new Set(wait?.options.map((o) => o.id) ?? []));
  const held = $derived(detail?.heldMessages ?? []);
  const active = $derived(run.status === "active");
  // The document on screen is the one this approval is about (a change rewrites it).
  const documentReady = $derived(approving && wait !== null && detail?.wait?.waitId === wait.waitId && !!detail.document);
  let section = $state<HTMLElement | null>(null);
  let routing = $state<string | null>(null);

  let answers = $state<Record<string, string>>({});
  let note = $state("");
  let change = $state("");
  let changing = $state(false);
  let sending = $state<string | null>(null);

  // A new wait (or another run) starts with empty answers.
  let lastWait = "";
  $effect(() => {
    const id = `${run.runId}:${wait?.waitId ?? ""}`;
    if (id !== lastWait) {
      lastWait = id;
      answers = {};
      note = "";
      change = "";
      changing = false;
    }
  });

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
    if (run.waitingForYou && run.stage === "ask") return i18n.t("requirements.status.ask", { round: Math.max(1, run.round) });
    if (run.waitingForYou && run.stage === "approve") return i18n.t("requirements.status.approve");
    return i18n.t("requirements.status.working", { stage: i18n.t(`requirements.stage.${run.stage}` as MessageKey) });
  });

  async function send(choice: "answer" | "proceed" | "escalate" | "approve" | "change"): Promise<void> {
    sending = choice;
    try {
      await requirements.respond(run, choice, {
        answers: Object.entries(answers).map(([questionId, answer]) => ({ questionId, answer })),
        note,
        change,
      });
    } finally {
      sending = null;
    }
  }

  const canAnswer = $derived(Object.values(answers).some((a) => a.trim().length > 0) || note.trim().length > 0);
</script>

<section bind:this={section} class="my-1.5 rounded-lg border border-accent/40 bg-surface-2 px-3 py-2 text-xs" aria-labelledby="{uid}-status" data-testid="requirements-card" data-run={run.runId}>
  <div class="flex min-w-0 items-center gap-2">
    <Icon name="tasks" size={13} class="shrink-0 text-accent" />
    <p id="{uid}-status" class="min-w-0 flex-1 font-medium" role="status" data-testid="requirements-status">{status}</p>
    {#if active}
      <button type="button" class="btn btn-sm" aria-label={i18n.t("requirements.cancelLabel")} disabled={sending !== null} onclick={() => void requirements.cancel(run.runId)} data-testid="requirements-cancel">{i18n.t("requirements.cancel")}</button>
    {/if}
  </div>
  {#if run.lastError}
    <p class="mt-1 text-2xs text-faint" data-testid="requirements-retrying">{i18n.t("requirements.status.error", { message: run.lastError })}</p>
  {/if}

  {#if asking && wait}
    <h3 class="mt-2 font-medium">{i18n.t("requirements.questions.title")}</h3>
    <p class="text-2xs text-faint">{i18n.t("requirements.questions.hint")}</p>
    <ol class="mt-1.5 space-y-2">
      {#each wait.questions as q, i (q.id)}
        <li data-testid="requirements-question" data-question={q.id}>
          <label class="block whitespace-pre-wrap break-words text-fg" for="{uid}-q{i}">{q.text}</label>
          {#if q.options.length}
            <div class="mt-1 flex flex-wrap gap-1" role="group" aria-label={i18n.t("requirements.answerLabel", { question: q.text })}>
              {#each q.options as option (option)}
                <button type="button" class="btn btn-sm" aria-pressed={answers[q.id] === option} aria-label={i18n.t("requirements.suggestedLabel", { option })} onclick={() => (answers = { ...answers, [q.id]: option })} data-testid="requirements-suggested" data-option={option}>{option}</button>
              {/each}
            </div>
          {/if}
          <textarea {...plainText}
            id="{uid}-q{i}"
            class="field mt-1 min-h-10 w-full text-xs"
            aria-label={i18n.t("requirements.answerLabel", { question: q.text })}
            maxlength={MAX_REQUIREMENTS_ANSWER}
            value={answers[q.id] ?? ""}
            oninput={(e) => (answers = { ...answers, [q.id]: (e.currentTarget as HTMLTextAreaElement).value })}
            disabled={sending !== null}
            data-testid="requirements-answer"
          ></textarea>
        </li>
      {/each}
    </ol>
    <label class="mt-2 block text-2xs text-muted" for="{uid}-note">{i18n.t("requirements.note")}</label>
    <textarea {...plainText} id="{uid}-note" class="field mt-1 min-h-10 w-full text-xs" maxlength={MAX_REQUIREMENTS_ANSWER} bind:value={note} disabled={sending !== null} data-testid="requirements-note"></textarea>
    <div class="mt-2 flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm btn-primary" disabled={sending !== null || !canAnswer} onclick={() => void send("answer")} data-testid="requirements-send">{sending === "answer" ? i18n.t("requirements.sending") : i18n.t("requirements.send")}</button>
      {#if offers.has("proceed")}
        <button type="button" class="btn btn-sm" disabled={sending !== null} onclick={() => void send("proceed")} data-testid="requirements-proceed">{i18n.t("requirements.proceed")}</button>
      {/if}
      {#if offers.has("escalate")}
        <button type="button" class="btn btn-sm" disabled={sending !== null} onclick={() => void send("escalate")} data-testid="requirements-escalate">{i18n.t("requirements.escalate")}</button>
      {/if}
    </div>
  {/if}

  {#if approving}
    <h3 class="mt-2 font-medium">{i18n.t("requirements.document.title")}</h3>
    <p class="text-2xs text-faint">{i18n.t("requirements.document.hint")}</p>
    {#if detail?.assumptionReason}
      <p class="mt-1 text-2xs text-warn" data-testid="requirements-assumed">{i18n.t("requirements.assumed")}</p>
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
