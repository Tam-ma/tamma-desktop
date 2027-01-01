/**
 * View models and pure presentation rules for `blocks.v1` piece-1 Desktop screens:
 * - Flow question cards (`more` folded, `sections` with missing-heading notices, unfolded status
 *   line directly under the question)
 * - App's own cards (before AI start, failed step, points card, late no, circle limit)
 * - Last-answer button state (stop-while-report-out keeps "End the run" until server answers
 *   `end`; button disappears immediately once the app knows the run ended, even from another
 *   computer)
 * - Run list row status ("can't be asked at the moment", other-computer End-only)
 * - End report (partial steps from saved results, outside changes, "who checked" links to exact
 *   check text for the version shown)
 */

export type BlocksV1CardKind =
  | 'flow_question'
  | 'before_ai_start'
  | 'failed_step'
  | 'points_card'
  | 'late_no'
  | 'circle_limit'
  | 'run_damaged'
  | 'unreadable_store'
  | 'private_value_found'
  | 'old_ai_running'
  | 'waiting_for_provider'
  | 'who_checks'
  | 'unreadable_message'
  | 'where_block_mismatch';

export type WordsRequirement = 'none' | 'may_stay_empty' | 'must_be_filled';

export interface BlocksV1WorkItem {
  stepId: string;
  title: string;
  content: string;
  version: number;
  isOnlyAPart?: boolean;
}

export interface BlocksV1ChangedFile {
  path: string;
  state: 'new' | 'changed' | 'modified' | 'deleted' | 'binary' | 'earlier_state_unknown';
  diff?: string;
  content?: string;
  summary?: string;
  sizeBytes?: number;
}

export interface BlocksV1CardOption {
  id: string;
  label: string;
  isYes: boolean;
  takesWords: WordsRequirement;
}

export interface BlocksV1RenderedSection {
  heading: string;
  sourceStep: string;
  /** `null` when the requested heading was not found in any shown text. */
  body: string | null;
}

export interface BlocksV1OpenPointItem {
  pointId: string;
  reason: string;
  showable: boolean;
  /** Points taken as-is on the points card stand on a line of their own. */
  takenAsIs?: boolean;
}

export interface BlocksV1CardModel {
  cardId: string;
  /** Stable question identity across replaced cards for the same question (Z9). */
  questionKey?: string;
  kind: BlocksV1CardKind;
  question: string;
  /** App-generated unfolded status line ("Still open: …", "Nothing is open", or "It can't be read what is open"). */
  statusLine: string;
  /** Optional explanation shown folded inside `<details>` — never hides chapter-1 items. */
  more?: string;
  /** The work itself shown on this card so a `yes` always covers shown work. */
  workItems?: BlocksV1WorkItem[];
  /** Changed files covered by a `yes` (including deleted and binary/non-text file states). */
  changedFiles?: BlocksV1ChangedFile[];
  /** Headings extracted from shown texts (duplicate headings from two texts are both listed). */
  sections: BlocksV1RenderedSection[];
  /** True when open points could not be read: no tick, only "Try again" and "End the run". */
  openPointsUnreadable: boolean;
  /** False when the work could not be shown: no `yes` button offered, card states `unshowableReason`. */
  workShowable: boolean;
  unshowableReason?: string;
  /** Optional `blocked` reply text shown on a failed-step card (never a result to accept). */
  blockedReplyText?: string;
  /** Open points shown on this card (each on its own line). */
  openPoints: BlocksV1OpenPointItem[];
  /** Partial steps derived directly from saved results (never dropped by card buttons). */
  partialSteps: string[];
  /** Whether the card offers a tick box to settle open points (always defaults to `false`). */
  offersTick: boolean;
  options: BlocksV1CardOption[];
}

export type LastAnswerEffect = 'default' | 'end_the_run' | 'work_on_it_again' | 'ask_me';

export interface LastAnswerButtonState {
  hasLastAnswer: boolean;
  runEnded: boolean;
  endedFromAnotherComputer: boolean;
  stopPressedWhileReportMayBeOut: boolean;
  serverAnsweredEnd: boolean;
  effect?: LastAnswerEffect;
  /** Short text of the last answer shown directly beside the button (CONTRACT line 94). */
  lastAnswerSummary?: string;
  /** Who gave the last answer ("You", "Level", "Orchestrator") shown beside the button. */
  lastAnswerAuthor?: string;
}

export interface LastAnswerButtonView {
  action: 'end_the_run' | 'no_not_this';
  label: string;
  endsRun: boolean;
  summary?: string;
  author?: string;
}

/**
 * Derives the button beside the person's last answer (r18 chapter 1, CONTRACT line 94 & 98):
 * 1. As soon as the app knows the run has ended (including ended from another computer), the
 *    button is gone immediately — it never waits for the end report page.
 * 2. If the person pressed stop while a report may already be with the server, until the server
 *    answers `end`, the button STILL says that it ends the run ("No, not this: end the run").
 * 3. Otherwise uses the four CONTRACT line 94 labels:
 *    - "No, not this"
 *    - "No, not this: end the run"
 *    - "No, not this: work on it again"
 *    - "No, not this: ask me"
 */
export function deriveLastAnswerButton(
  state: LastAnswerButtonState,
): LastAnswerButtonView | null {
  if (!state.hasLastAnswer) {
    return null;
  }
  if (state.runEnded || state.endedFromAnotherComputer) {
    return null;
  }
  const meta = {
    ...(state.lastAnswerSummary ? { summary: state.lastAnswerSummary } : {}),
    ...(state.lastAnswerAuthor ? { author: state.lastAnswerAuthor } : {}),
  };
  if (state.stopPressedWhileReportMayBeOut && !state.serverAnsweredEnd) {
    return {
      action: 'end_the_run',
      label: 'No, not this: end the run',
      endsRun: true,
      ...meta,
    };
  }
  switch (state.effect) {
    case 'end_the_run':
      return {
        action: 'end_the_run',
        label: 'No, not this: end the run',
        endsRun: true,
        ...meta,
      };
    case 'work_on_it_again':
      return {
        action: 'no_not_this',
        label: 'No, not this: work on it again',
        endsRun: false,
        ...meta,
      };
    case 'ask_me':
      return {
        action: 'no_not_this',
        label: 'No, not this: ask me',
        endsRun: false,
        ...meta,
      };
    default:
      return {
        action: 'no_not_this',
        label: 'No, not this',
        endsRun: false,
        ...meta,
      };
  }
}

/** Builds one of the standard app cards with its required buttons and status line. */
export function buildAppCardModel(
  kind:
    | 'run_damaged'
    | 'unreadable_store'
    | 'private_value_found'
    | 'old_ai_running'
    | 'waiting_for_provider'
    | 'who_checks'
    | 'unreadable_message'
    | 'where_block_mismatch',
  cardId: string,
  detail: string,
): BlocksV1CardModel {
  const base: Omit<BlocksV1CardModel, 'kind' | 'question' | 'statusLine' | 'options'> = {
    cardId,
    sections: [],
    openPointsUnreadable: kind === 'unreadable_store',
    workShowable: true,
    openPoints: [],
    partialSteps: [],
    offersTick: false,
  };
  switch (kind) {
    case 'run_damaged':
      return {
        ...base,
        kind,
        question: 'This run cannot continue because its record is damaged.',
        statusLine: detail,
        options: [{ id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' }],
      };
    case 'unreadable_store':
      return {
        ...base,
        kind,
        question: detail || 'A required record could not be read right now.',
        statusLine: "It can't be read what is open",
        options: [
          { id: 'try_again', label: 'Try again', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'private_value_found':
      return {
        ...base,
        kind,
        question: 'Private values could not be checked or removed safely.',
        statusLine: detail,
        options: [
          { id: 'try_again', label: 'Try again', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'old_ai_running':
      return {
        ...base,
        kind,
        question: 'An earlier AI step may still be running.',
        statusLine: detail,
        options: [
          { id: 'look_again', label: 'Look again', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'waiting_for_provider':
      return {
        ...base,
        kind,
        question: 'Waiting for an AI provider.',
        statusLine: detail,
        options: [
          { id: 'choose_another_ai', label: 'Choose another AI', isYes: false, takesWords: 'none' },
          { id: 'wait', label: 'Wait', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'who_checks':
      return {
        ...base,
        kind,
        question: 'Who may check this work?',
        statusLine: detail,
        options: [
          { id: 'choose_another_ai', label: 'Choose another AI', isYes: false, takesWords: 'none' },
          {
            id: 'same_model_fresh',
            label: 'Use the same model (fresh start)',
            isYes: false,
            takesWords: 'none',
          },
          {
            id: 'let_same_ai_check',
            label: 'Let the same AI check',
            isYes: false,
            takesWords: 'none',
          },
          { id: 'wait', label: 'Wait', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'unreadable_message':
      return {
        ...base,
        kind,
        question: 'The words of a message could not be read.',
        statusLine: detail,
        options: [
          { id: 'try_again', label: 'Try again', isYes: false, takesWords: 'none' },
          { id: 'go_on_without_it', label: 'Go on without it', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
    case 'where_block_mismatch':
      return {
        ...base,
        kind,
        question: 'The server is at another place in this run than this computer',
        statusLine: detail,
        options: [
          { id: 'look_again', label: 'Look again', isYes: false, takesWords: 'none' },
          { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
        ],
      };
  }
}

/**
 * Returns the effective options allowed on `card`:
 * - When `openPointsUnreadable` is true: ONLY "Try again" and "End the run".
 * - When `workShowable` is false: strips every `isYes` option so nobody can accept unshowable work.
 */
export function effectiveCardOptions(card: BlocksV1CardModel): BlocksV1CardOption[] {
  if (card.openPointsUnreadable) {
    return [
      { id: 'try_again', label: 'Try again', isYes: false, takesWords: 'none' },
      { id: 'end_the_run', label: 'End the run', isYes: false, takesWords: 'none' },
    ];
  }
  if (!card.workShowable) {
    return card.options.filter((opt) => !opt.isYes);
  }
  return card.options;
}

/** Whether a tick checkbox may be shown on `card` (never when open points are unreadable or work is unshowable). */
export function cardShowsTick(card: BlocksV1CardModel): boolean {
  return card.offersTick && !card.openPointsUnreadable && card.workShowable;
}

export interface BlocksV1RunListEntry {
  runId: string;
  flow: string;
  version: string;
  block: string;
  onThisComputer: boolean;
  hasLocalRecord: boolean;
  serverCannotAskNow: boolean;
}

export interface BlocksV1RunRowView {
  runId: string;
  statusText: string;
  canContinue: boolean;
  canEndOnly: boolean;
}

/** Derives the run-list display for a `blocks.v1` run. */
export function deriveBlocksV1RunRow(entry: BlocksV1RunListEntry): BlocksV1RunRowView {
  if (entry.serverCannotAskNow) {
    return {
      runId: entry.runId,
      statusText: "can't be asked at the moment",
      canContinue: false,
      canEndOnly: false,
    };
  }
  if (!entry.onThisComputer || !entry.hasLocalRecord) {
    return {
      runId: entry.runId,
      statusText: entry.onThisComputer
        ? 'No local record on this computer'
        : 'Belongs to another computer',
      canContinue: false,
      canEndOnly: true,
    };
  }
  return {
    runId: entry.runId,
    statusText: 'Open',
    canContinue: true,
    canEndOnly: false,
  };
}

export interface WhoCheckedLink {
  checkStepId: string;
  checkerLabel: string;
  versionShown: number;
  checkTextId: string;
  status: 'passed' | 'not_good' | 'not_done';
}

export interface BlocksV1EndReportModel {
  runId: string;
  outcome: string;
  /** Partial results derived directly from saved results. */
  partialSteps: string[];
  missingSteps: string[];
  /** Outside-changed file notices (always named even when content or filename is hidden). */
  outsideChanges: string[];
  /** "Who checked" entries linked to the exact check text for the version shown. */
  whoChecked: WhoCheckedLink[];
}
