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
  | 'circle_limit';

export type WordsRequirement = 'none' | 'may_stay_empty' | 'must_be_filled';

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
  kind: BlocksV1CardKind;
  question: string;
  /** App-generated unfolded status line ("Still open: …", "Nothing is open", or "It can't be read what is open"). */
  statusLine: string;
  /** Optional explanation shown folded inside `<details>` — never hides chapter-1 items. */
  more?: string;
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

export interface LastAnswerButtonState {
  hasLastAnswer: boolean;
  runEnded: boolean;
  endedFromAnotherComputer: boolean;
  stopPressedWhileReportMayBeOut: boolean;
  serverAnsweredEnd: boolean;
}

export interface LastAnswerButtonView {
  action: 'end_the_run' | 'no_not_this';
  label: string;
  endsRun: boolean;
}

/**
 * Derives the button beside the person's last answer (r18 chapter 1):
 * 1. As soon as the app knows the run has ended (including ended from another computer), the
 *    button is gone immediately — it never waits for the end report page.
 * 2. If the person pressed stop while a report may already be with the server, until the server
 *    answers `end`, the button STILL says that it ends the run (not only "No, not this").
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
  if (state.stopPressedWhileReportMayBeOut && !state.serverAnsweredEnd) {
    return {
      action: 'end_the_run',
      label: 'End the run',
      endsRun: true,
    };
  }
  return {
    action: 'no_not_this',
    label: 'No, not this',
    endsRun: false,
  };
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
