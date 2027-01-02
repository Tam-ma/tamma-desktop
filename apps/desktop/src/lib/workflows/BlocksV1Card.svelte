<script lang="ts">
  import { plainText } from '../text-entry';
  import {
    cardShowsTick,
    deriveLastAnswerButton,
    effectiveCardOptions,
    type BlocksV1CardModel,
    type BlocksV1CardOption,
    type LastAnswerButtonState,
  } from './blocks-v1';

  interface Props {
    card: BlocksV1CardModel;
    lastAnswerState?: LastAnswerButtonState;
    submitting?: boolean;
    feedbackMessage?: string | null;
    onChoose?: (optionId: string, payload: { tickChecked: boolean; words?: string }) => void;
    onLastAnswerAction?: (action: 'end_the_run' | 'no_not_this') => void;
  }

  let {
    card,
    lastAnswerState,
    submitting = false,
    feedbackMessage = null,
    onChoose,
    onLastAnswerAction,
  }: Props = $props();

  let tickChecked = $state(false);
  let wordsByOption = $state<Record<string, string>>({});
  let lastQuestionKey = $state<string | null>(null);

  $effect(() => {
    void card.cardId;
    const nextQuestionKey = card.questionKey ?? card.question;
    // Always reset the tick on any new/replaced card so a tick never carries over.
    tickChecked = false;
    // Z9: preserve typed words when a card is replaced for the SAME question (e.g. void_reask
    // or already_answered); clear only when moving to a different question.
    if (lastQuestionKey !== null && lastQuestionKey !== nextQuestionKey) {
      wordsByOption = {};
    }
    lastQuestionKey = nextQuestionKey;
  });

  let options = $derived(effectiveCardOptions(card));
  let showTick = $derived(cardShowsTick(card));
  let lastAnswerBtn = $derived(
    !card.openPointsUnreadable && lastAnswerState
      ? deriveLastAnswerButton(lastAnswerState)
      : null,
  );

  function canSubmit(opt: BlocksV1CardOption): boolean {
    if (submitting) return false;
    if (opt.takesWords === 'must_be_filled') {
      return (wordsByOption[opt.id] ?? '').trim().length > 0;
    }
    return true;
  }

  function submit(opt: BlocksV1CardOption) {
    if (!canSubmit(opt)) return;
    const rawWords = wordsByOption[opt.id];
    const payload: { tickChecked: boolean; words?: string } = {
      tickChecked: showTick ? tickChecked : false,
    };
    if (opt.takesWords !== 'none' && rawWords !== undefined) {
      payload.words = rawWords;
    }
    onChoose?.(opt.id, payload);
  }
</script>

<section class="blocks-v1-card" data-testid="blocks-v1-card" data-card-kind={card.kind}>
  <h3 class="blocks-v1-question" data-testid="blocks-v1-question">{card.question}</h3>

  <!-- App's own unfolded status line directly under the question: NEVER folded -->
  <p class="blocks-v1-status-line" data-testid="blocks-v1-status-line">{card.statusLine}</p>

  {#if !card.workShowable}
    <p class="blocks-v1-unshowable" data-testid="blocks-v1-unshowable">
      {card.unshowableReason ?? 'This work cannot be shown and cannot be accepted.'}
    </p>
  {/if}

  {#if card.blockedReplyText}
    <div class="blocks-v1-blocked-reply" data-testid="blocks-v1-blocked-reply">
      {card.blockedReplyText}
    </div>
  {/if}

  {#if card.workShowable && card.workItems && card.workItems.length > 0}
    <div class="blocks-v1-work-items" data-testid="blocks-v1-work-items">
      {#each card.workItems as item (`${item.stepId}-v${item.version}`)}
        <article class="blocks-v1-work-item" data-testid="blocks-v1-work-item" data-step-id={item.stepId}>
          <h4>
            {item.title} (v{item.version})
            {#if item.isOnlyAPart}
              <span data-testid="blocks-v1-work-item-part">Only a part</span>
            {/if}
          </h4>
          <pre data-testid="blocks-v1-work-item-content">{item.content}</pre>
        </article>
      {/each}
    </div>
  {/if}

  <!-- X11 & Z4: keep changedFiles visible even when workShowable is false (e.g. binary/deleted/oversized) -->
  {#if card.changedFiles && card.changedFiles.length > 0}
    <div class="blocks-v1-changed-files" data-testid="blocks-v1-changed-files">
      {#each card.changedFiles as file, idx (`${file.path}-${file.state}-${idx}`)}
        <article
          class="blocks-v1-changed-file"
          data-testid="blocks-v1-changed-file"
          data-file-state={file.state}
        >
          <h4>
            {file.path}
            {#if file.state === 'new'}
              <span data-testid="blocks-v1-changed-file-new">New</span>
            {:else if file.state === 'changed' || file.state === 'modified'}
              <span data-testid="blocks-v1-changed-file-changed">Changed</span>
            {:else if file.state === 'deleted'}
              <span data-testid="blocks-v1-changed-file-deleted">{file.summary ?? 'Deleted'}</span>
            {:else if file.state === 'binary'}
              <span data-testid="blocks-v1-changed-file-binary">
                {file.summary ?? 'Binary file — content cannot be shown'}
              </span>
            {:else if file.state === 'earlier_state_unknown'}
              <span data-testid="blocks-v1-changed-file-earlier-unknown">Earlier state unknown</span>
            {/if}
          </h4>
          {#if file.summary && file.state !== 'binary' && file.state !== 'deleted'}
            <p class="blocks-v1-changed-file-summary" data-testid="blocks-v1-changed-file-summary">
              {file.summary}
            </p>
          {/if}
          {#if file.diff && file.diff.length > 0}
            <pre data-testid="blocks-v1-changed-file-diff">{file.diff}</pre>
          {/if}
          {#if file.state === 'earlier_state_unknown' && file.content !== undefined}
            <pre data-testid="blocks-v1-changed-file-content">{file.content}</pre>
          {:else if (file.state === 'new' || file.state === 'changed' || file.state === 'modified') && file.content !== undefined}
            <details class="blocks-v1-changed-file-full" data-testid="blocks-v1-changed-file-full">
              <summary>Show full file</summary>
              <pre data-testid="blocks-v1-changed-file-content">{file.content}</pre>
            </details>
          {/if}
        </article>
      {/each}
    </div>
  {/if}

  {#if card.sections.length > 0}
    <div class="blocks-v1-sections" data-testid="blocks-v1-sections">
      {#each card.sections as sec, idx (`${sec.heading}-${sec.sourceStep}-${idx}`)}
        <div class="blocks-v1-section" data-testid="blocks-v1-section">
          <h4>{sec.heading}</h4>
          {#if sec.body !== null}
            <p>{sec.body}</p>
          {:else}
            <p data-testid="blocks-v1-missing-section">
              Section missing: {sec.heading}
            </p>
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  {#if card.openPoints.length > 0}
    <ul class="blocks-v1-open-points" data-testid="blocks-v1-open-points">
      {#each card.openPoints as pt (pt.pointId)}
        <li data-testid="blocks-v1-open-point" data-taken-as-is={pt.takenAsIs ? 'true' : 'false'}>
          {pt.reason}
        </li>
      {/each}
    </ul>
  {/if}

  {#if card.partialSteps.length > 0}
    <p class="blocks-v1-partials" data-testid="blocks-v1-partials">
      Only a part: {card.partialSteps.join(', ')}
    </p>
  {/if}

  {#if card.more}
    <details class="blocks-v1-more" data-testid="blocks-v1-more">
      <summary>Details</summary>
      <p>{card.more}</p>
    </details>
  {/if}

  {#if showTick}
    <label class="blocks-v1-tick" data-testid="blocks-v1-tick-label">
      <input
        type="checkbox"
        bind:checked={tickChecked}
        data-testid="blocks-v1-tick"
      />
      Take these as they are
    </label>
  {/if}

  <div class="blocks-v1-options" data-testid="blocks-v1-options">
    {#each options as opt (opt.id)}
      <div class="blocks-v1-option-row">
        {#if opt.takesWords !== 'none'}
          <input
            type="text"
            {...plainText}
            aria-label={`Words for ${opt.label}`}
            placeholder={opt.takesWords === 'must_be_filled' ? 'Write your direction (required)' : 'Optional note'}
            value={wordsByOption[opt.id] ?? ''}
            oninput={(e) => {
              wordsByOption = { ...wordsByOption, [opt.id]: e.currentTarget.value };
            }}
            data-testid={`blocks-v1-words-${opt.id}`}
          />
        {/if}
        <button
          type="button"
          disabled={!canSubmit(opt)}
          onclick={() => submit(opt)}
          data-testid={`blocks-v1-option-${opt.id}`}
        >
          {opt.label}
        </button>
      </div>
    {/each}
  </div>

  {#if feedbackMessage}
    <p class="blocks-v1-action-feedback" role="status" data-testid="blocks-v1-action-feedback">
      {feedbackMessage}
    </p>
  {/if}

  {#if lastAnswerBtn}
    <div class="blocks-v1-last-answer-bar" data-testid="blocks-v1-last-answer-bar">
      {#if lastAnswerBtn.summary || lastAnswerBtn.author}
        <span class="blocks-v1-last-answer-meta" data-testid="blocks-v1-last-answer-meta">
          {#if lastAnswerBtn.author}{`${lastAnswerBtn.author === 'person' ? 'You' : lastAnswerBtn.author}: `}{/if}{lastAnswerBtn.summary ?? ''}
        </span>
      {/if}
      <button
        type="button"
        disabled={submitting}
        onclick={() => onLastAnswerAction?.(lastAnswerBtn.action)}
        data-testid="blocks-v1-last-answer-button"
        data-ends-run={lastAnswerBtn.endsRun ? 'true' : 'false'}
      >
        {lastAnswerBtn.label}
      </button>
    </div>
  {/if}
</section>
