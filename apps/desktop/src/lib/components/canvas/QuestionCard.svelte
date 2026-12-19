<!--
  Interactive question card for Tamma's `chat.ask` prompts: renders Markdown-formatted
  questions with clickable suggested answers plus an open-text box. When multiple structured
  questions are asked, presents them as a step-by-step tabbed wizard (one question per step
  with Back/Next and clickable step tabs so answers can be revised until final submit).
  Once answered, keeps both the formatted question(s) and the user's answer visible on the
  same card.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { plainText } from "../../text-entry";
  import Icon from "../primitives/Icon.svelte";
  import MarkdownText from "../primitives/MarkdownText.svelte";

  let { message }: { message: MessageItem } = $props();

  const uid = $props.id();
  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

  const questions = $derived(message.askQuestions ?? []);
  const options = $derived(message.askOptions ?? []);
  const answered = $derived(Boolean(message.answeredText && message.answeredText.trim().length > 0));
  const superseded = $derived.by(() => {
    if (answered) return false;
    const pid = daemon.chatProjectId;
    if (!pid) return false;
    const thread = daemon.state.threads[pid];
    if (!thread) return false;
    const idx = thread.findIndex((row) => row.id === message.id);
    if (idx < 0) return false;
    return thread.slice(idx + 1).some((row) => row.kind === "message" && row.role === "user");
  });
  const closed = $derived(answered || superseded);
  const multiStep = $derived(questions.length > 1);

  const synthesized = $derived(
    questions.length === 1
      ? (questions[0]?.text.trim() ?? "")
      : questions.map((q, i) => `${i + 1}. ${q.text.trim()}`).join("\n"),
  );
  const showIntro = $derived(
    questions.length === 0 || (message.text.trim().length > 0 && message.text.trim() !== synthesized),
  );

  let singleDraft = $state("");
  let multiDrafts = $state<Record<string, string>>({});
  let activeStep = $state(0);
  let sending = $state(false);
  let error = $state<string | null>(null);

  let lastMessageId = "";
  $effect(() => {
    if (message.id !== lastMessageId) {
      lastMessageId = message.id;
      singleDraft = "";
      multiDrafts = {};
      activeStep = 0;
      error = null;
    }
  });

  const clampedStep = $derived(
    questions.length > 0 ? Math.min(Math.max(0, activeStep), questions.length - 1) : 0,
  );
  const currentQuestion = $derived(questions[clampedStep] ?? null);
  const isFirstStep = $derived(clampedStep === 0);
  const isLastStep = $derived(questions.length <= 1 || clampedStep === questions.length - 1);

  function composeAnswer(): string {
    if (questions.length > 0) {
      const answeredParts = questions
        .map((q, idx) => {
          const val = (multiDrafts[q.id] ?? "").trim();
          if (!val) return null;
          return questions.length === 1 ? val : `${idx + 1}. ${val}`;
        })
        .filter((part): part is string => part !== null);
      return answeredParts.join("\n");
    }
    return singleDraft.trim();
  }

  const canSend = $derived(!closed && !sending && composeAnswer().length > 0);

  function pickSingleOption(option: string): void {
    singleDraft = option;
    error = null;
  }

  function pickMultiOption(questionId: string, option: string): void {
    multiDrafts = { ...multiDrafts, [questionId]: option };
    error = null;
  }

  function goToStep(index: number): void {
    if (index < 0 || index >= questions.length) return;
    activeStep = index;
    error = null;
  }

  function onTabKeydown(e: KeyboardEvent, index: number): void {
    const rtl = typeof document !== "undefined" && document.documentElement.dir === "rtl";
    const nextKey = rtl ? "ArrowLeft" : "ArrowRight";
    const prevKey = rtl ? "ArrowRight" : "ArrowLeft";
    let target: number | null = null;
    if (e.key === nextKey) target = (index + 1) % questions.length;
    else if (e.key === prevKey) target = (index - 1 + questions.length) % questions.length;
    else if (e.key === "Home") target = 0;
    else if (e.key === "End") target = questions.length - 1;
    if (target === null) return;
    e.preventDefault();
    goToStep(target);
    const el = typeof document !== "undefined" ? document.getElementById(`${uid}-tab-${target}`) : null;
    el?.focus();
  }

  async function submit(): Promise<void> {
    const text = composeAnswer();
    if (!text || sending || closed) return;
    sending = true;
    error = null;
    try {
      const commandId =
        typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
          ? crypto.randomUUID()
          : `ask-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      await daemon.sendOrc(text, commandId, undefined, null, message.id);
    } catch {
      error = i18n.t("chat.question.sendFailed");
    } finally {
      sending = false;
    }
  }

  function onKeydown(e: KeyboardEvent): void {
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      if (multiStep && !isLastStep) goToStep(clampedStep + 1);
      else void submit();
    }
  }
</script>

<section
  class="my-1.5 rounded-lg border {closed ? 'border-line bg-surface-2/80' : 'border-accent/40 bg-surface-2'} px-4 py-3 text-sm"
  aria-labelledby="{uid}-title"
  data-testid="question-card"
  data-message-id={message.id}
  data-answered={answered ? "true" : "false"}
>
  <div class="flex min-w-0 items-center justify-between gap-2">
    <div class="flex min-w-0 items-center gap-2">
      <Icon
        name={answered ? "checkCircle" : "message"}
        size={15}
        class="shrink-0 {answered ? 'text-ok' : closed ? 'text-muted' : 'text-accent'}"
      />
      <h3 id="{uid}-title" class="truncate text-xs font-semibold text-fg">
        {i18n.t("chat.question.title")}
      </h3>
      {#if !closed && multiStep}
        <span class="text-2xs text-muted" data-testid="question-card-step-counter">
          {i18n.t("chat.question.stepOf", { current: clampedStep + 1, total: questions.length })}
        </span>
      {/if}
    </div>
    <div class="flex shrink-0 items-center gap-2">
      {#if !superseded}
        <span
          class="chip !h-5 text-2xs {answered ? 'border-ok/40 bg-ok/10 text-ok' : 'border-accent/40 bg-accent/10 text-accent'}"
          data-testid="question-card-status"
        >
          {#if answered}<Icon name="check" size={11} />{/if}{i18n.t(
            answered ? "chat.question.answered" : "chat.question.waiting",
          )}
        </span>
      {/if}
      <span class="text-2xs text-faint">{time(message.at)}</span>
    </div>
  </div>

  {#if showIntro}
    <div class="mt-2.5" data-testid="question-card-prompt">
      <MarkdownText class="text-sm leading-relaxed" text={message.text} />
    </div>
  {/if}

  {#if questions.length > 0 && !closed}
    {#if multiStep}
      <div
        class="mt-2.5 flex flex-wrap items-center gap-1.5"
        role="tablist"
        aria-label={i18n.t("chat.question.title")}
        data-testid="question-card-steps"
      >
        {#each questions as q, i (q.id)}
          {@const active = i === clampedStep}
          {@const hasAnswer = (multiDrafts[q.id] ?? "").trim().length > 0}
          <button
            type="button"
            role="tab"
            id="{uid}-tab-{i}"
            tabindex={active ? 0 : -1}
            aria-selected={active}
            aria-controls="{uid}-panel"
            class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-2xs transition-colors {active
              ? 'border-accent bg-accent/15 font-semibold text-fg'
              : hasAnswer
                ? 'border-ok/40 bg-ok/10 text-ok hover:border-ok'
                : 'border-line bg-surface text-muted hover:text-fg'}"
            disabled={sending}
            onclick={() => goToStep(i)}
            onkeydown={(e) => onTabKeydown(e, i)}
            data-testid="question-card-step-tab"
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
        id="{uid}-panel"
        role={multiStep ? "tabpanel" : undefined}
        aria-labelledby={multiStep ? `${uid}-tab-${clampedStep}` : undefined}
        class="mt-2.5 rounded-md border border-line/70 bg-surface px-3.5 py-3"
        data-testid="question-card-item"
        data-question={q.id}
        data-step={clampedStep}
      >
        <div class="min-w-0">
          <MarkdownText class="text-sm leading-relaxed" text={q.text} />
        </div>

        {#if q.options.length > 0}
          <div class="mt-2.5">
            <p class="mb-1.5 text-2xs font-medium text-muted">{i18n.t("chat.question.suggestedHeading")}</p>
            <div
              class="flex flex-wrap gap-1.5"
              role="group"
              aria-label={i18n.t("requirements.answerLabel", { question: q.text })}
            >
              {#each q.options as option (option)}
                {@const selected = (multiDrafts[q.id] ?? "") === option}
                <button
                  type="button"
                  class="btn btn-sm h-auto py-1 text-start whitespace-normal {selected
                    ? 'border-accent bg-accent/15 font-medium text-fg'
                    : ''}"
                  aria-pressed={selected}
                  disabled={sending}
                  onclick={() => pickMultiOption(q.id, option)}
                  data-testid="question-card-option"
                  data-question={q.id}
                  data-option={option}
                >
                  {option}
                </button>
              {/each}
            </div>
          </div>
        {/if}

        <textarea
          {...plainText}
          id="{uid}-q{clampedStep}"
          class="field mt-2.5 min-h-12 w-full text-xs"
          aria-label={i18n.t("requirements.answerLabel", { question: q.text })}
          placeholder={i18n.t(
            q.options.length > 0
              ? "chat.question.openOrPickPlaceholder"
              : "chat.question.openPlaceholder",
          )}
          value={multiDrafts[q.id] ?? ""}
          oninput={(e) => {
            multiDrafts = { ...multiDrafts, [q.id]: (e.currentTarget as HTMLTextAreaElement).value };
            error = null;
          }}
          onkeydown={onKeydown}
          disabled={sending}
          data-testid="question-card-input"
          data-question={q.id}
        ></textarea>
      </div>
    {/if}
  {:else if questions.length > 0 && closed}
    <ol class="mt-2.5 space-y-2" data-testid="question-card-list">
      {#each questions as q, i (q.id)}
        <li
          class="rounded-md border border-line/60 bg-surface px-3 py-2"
          data-testid="question-card-item"
          data-question={q.id}
        >
          <div class="flex items-start gap-2">
            {#if multiStep}
              <span class="mt-0.5 inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-surface-2 text-2xs font-semibold text-muted">
                {i + 1}
              </span>
            {/if}
            <div class="min-w-0 flex-1">
              <MarkdownText class="text-sm leading-relaxed" text={q.text} />
            </div>
          </div>
        </li>
      {/each}
    </ol>
  {:else if !closed}
    {#if options.length > 0}
      <div class="mt-2.5">
        <p class="mb-1.5 text-2xs font-medium text-muted">{i18n.t("chat.question.suggestedHeading")}</p>
        <div
          class="flex flex-wrap gap-1.5"
          role="group"
          aria-label={i18n.t("chat.question.suggestedHeading")}
        >
          {#each options as option (option)}
            {@const selected = singleDraft === option}
            <button
              type="button"
              class="btn btn-sm h-auto py-1 text-start whitespace-normal {selected
                ? 'border-accent bg-accent/15 font-medium text-fg'
                : ''}"
              aria-pressed={selected}
              disabled={sending}
              onclick={() => pickSingleOption(option)}
              data-testid="question-card-option"
              data-option={option}
            >
              {option}
            </button>
          {/each}
        </div>
      </div>
    {/if}

    <textarea
      {...plainText}
      id="{uid}-answer"
      class="field mt-2.5 min-h-12 w-full text-xs"
      aria-label={i18n.t("chat.question.yourAnswer")}
      placeholder={i18n.t(
        options.length > 0 ? "chat.question.openOrPickPlaceholder" : "chat.question.openPlaceholder",
      )}
      bind:value={singleDraft}
      oninput={() => (error = null)}
      onkeydown={onKeydown}
      disabled={sending}
      data-testid="question-card-input"
    ></textarea>
  {/if}

  {#if !closed}
    <div class="mt-2.5 flex items-center justify-between gap-2">
      <div>
        {#if multiStep && !isFirstStep}
          <button
            type="button"
            class="btn btn-sm"
            disabled={sending}
            onclick={() => goToStep(clampedStep - 1)}
            data-testid="question-card-back"
          >
            <Icon name="arrowLeft" size={12} class="rtl:-scale-x-100" />{i18n.t("chat.question.back")}
          </button>
        {/if}
      </div>
      <div class="flex items-center gap-2">
        {#if multiStep && !isLastStep}
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={sending}
            onclick={() => goToStep(clampedStep + 1)}
            data-testid="question-card-next"
          >
            {i18n.t("chat.question.next")}<Icon name="arrowRight" size={12} class="rtl:-scale-x-100" />
          </button>
        {:else}
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={!canSend}
            onclick={() => void submit()}
            data-testid="question-card-send"
          >
            <Icon name="send" size={12} />{sending
              ? i18n.t("chat.question.sending")
              : i18n.t("chat.question.send")}
          </button>
        {/if}
      </div>
    </div>
    {#if error}
      <p class="mt-1.5 text-xs text-danger" role="alert" data-testid="question-card-error">{error}</p>
    {/if}
  {:else if message.answeredText}
    <div
      class="mt-3 rounded-md border border-ok/30 bg-bubble/70 px-3 py-2"
      data-testid="question-card-answer"
    >
      <div class="flex items-center justify-between gap-2 text-2xs font-medium text-muted">
        <span>{i18n.t("chat.question.yourAnswer")}</span>
        {#if message.answeredAt}
          <span class="text-faint">{time(message.answeredAt)}</span>
        {/if}
      </div>
      <div class="mt-1 text-fg">
        <MarkdownText class="text-sm leading-relaxed" text={message.answeredText} />
      </div>
    </div>
  {/if}
</section>
