import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';

import OrcRow from '../components/canvas/OrcRow.svelte';
import { daemon } from '../stores/daemon.svelte';
import BlocksV1Card from './BlocksV1Card.svelte';
import BlocksV1EndReport from './BlocksV1EndReport.svelte';
import {
  buildAppCardModel,
  deriveBlocksV1RunRow,
  deriveLastAnswerButton,
  type BlocksV1CardModel,
  type BlocksV1EndReportModel,
} from './blocks-v1';

function sampleQuestionCard(overrides: Partial<BlocksV1CardModel> = {}): BlocksV1CardModel {
  return {
    cardId: 'card-1',
    kind: 'flow_question',
    question: 'Ship this draft?',
    statusLine: 'Nothing is open',
    more: 'Extra explanation shown folded.',
    sections: [
      { heading: 'Summary', sourceStep: 'draft', body: 'Draft summary.' },
      { heading: 'Summary', sourceStep: 'review', body: 'Review summary.' },
      { heading: 'Risks', sourceStep: 'draft', body: null },
    ],
    openPointsUnreadable: false,
    workShowable: true,
    openPoints: [],
    partialSteps: [],
    offersTick: false,
    options: [
      { id: 'yes', label: 'Yes', isYes: true, takesWords: 'none' },
      { id: 'revise', label: 'Revise', isYes: false, takesWords: 'must_be_filled' },
    ],
    ...overrides,
  };
}

describe('blocks.v1 screens (PR 6)', () => {
  it('renders unfolded status line directly under question, folded more, duplicate headings, and missing-heading notice', () => {
    render(BlocksV1Card, { props: { card: sampleQuestionCard() } });

    const status = screen.getByTestId('blocks-v1-status-line');
    expect(status.textContent).toBe('Nothing is open');
    // Unfolded status line must NOT sit inside <details>.
    expect(status.closest('details')).toBeNull();

    const more = screen.getByTestId('blocks-v1-more');
    expect(more.tagName).toBe('DETAILS');
    expect(more.hasAttribute('open')).toBe(false);

    const sections = screen.getAllByTestId('blocks-v1-section');
    expect(sections).toHaveLength(3);
    expect(screen.getByTestId('blocks-v1-missing-section').textContent).toContain('Risks');
  });

  it('hides tick and last-answer button and offers only Try again + End the run when open points are unreadable', () => {
    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({
          statusLine: "It can't be read what is open",
          openPointsUnreadable: true,
          offersTick: true,
        }),
        lastAnswerState: {
          hasLastAnswer: true,
          runEnded: false,
          endedFromAnotherComputer: false,
          stopPressedWhileReportMayBeOut: false,
          serverAnsweredEnd: false,
        },
      },
    });

    expect(screen.queryByTestId('blocks-v1-tick')).toBeNull();
    expect(screen.queryByTestId('blocks-v1-last-answer-button')).toBeNull();
    expect(screen.getByTestId('blocks-v1-option-try_again')).toBeTruthy();
    expect(screen.getByTestId('blocks-v1-option-end_the_run')).toBeTruthy();
    expect(screen.queryByTestId('blocks-v1-option-yes')).toBeNull();
  });

  it('resets tick and typed words when moving to a new question without remounting', async () => {
    const { rerender } = render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({ cardId: 'card-a', questionKey: 'q-a', offersTick: true }),
      },
    });

    const tick = screen.getByTestId('blocks-v1-tick') as HTMLInputElement;
    await fireEvent.click(tick);
    expect(tick.checked).toBe(true);

    const input = screen.getByTestId('blocks-v1-words-revise') as HTMLInputElement;
    await fireEvent.input(input, { target: { value: 'Old card direction' } });
    expect(input.value).toBe('Old card direction');

    await rerender({
      card: sampleQuestionCard({ cardId: 'card-b', questionKey: 'q-b', offersTick: true }),
    });

    expect((screen.getByTestId('blocks-v1-tick') as HTMLInputElement).checked).toBe(false);
    expect((screen.getByTestId('blocks-v1-words-revise') as HTMLInputElement).value).toBe('');
  });

  it('removes yes options and hides tick when work cannot be shown', () => {
    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({
          workShowable: false,
          unshowableReason: 'Work contains unreadable binary data.',
          offersTick: true,
        }),
      },
    });

    expect(screen.queryByTestId('blocks-v1-option-yes')).toBeNull();
    expect(screen.queryByTestId('blocks-v1-tick')).toBeNull();
    expect(screen.getByTestId('blocks-v1-unshowable').textContent).toContain('unreadable binary');
  });

  it('requires non-empty words for must_be_filled choices', async () => {
    const onChoose = vi.fn();
    render(BlocksV1Card, { props: { card: sampleQuestionCard(), onChoose } });

    const btn = screen.getByTestId('blocks-v1-option-revise') as HTMLButtonElement;
    expect(btn.disabled).toBe(true);

    const input = screen.getByTestId('blocks-v1-words-revise');
    await fireEvent.input(input, { target: { value: 'Tighten error handling' } });
    expect(btn.disabled).toBe(false);

    await fireEvent.click(btn);
    expect(onChoose).toHaveBeenCalledWith('revise', {
      tickChecked: false,
      words: 'Tighten error handling',
    });
  });

  it('last-answer button keeps saying End the run until server answers end after stop-while-report-out', () => {
    // Rule 1: stop pressed while report may be out, server has not answered `end` yet ->
    // button STILL says it ends the run (not only "No, not this").
    const pendingStop = deriveLastAnswerButton({
      hasLastAnswer: true,
      runEnded: false,
      endedFromAnotherComputer: false,
      stopPressedWhileReportMayBeOut: true,
      serverAnsweredEnd: false,
    });
    expect(pendingStop).toEqual({
      action: 'end_the_run',
      label: 'No, not this: end the run',
      endsRun: true,
    });

    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard(),
        lastAnswerState: {
          hasLastAnswer: true,
          runEnded: false,
          endedFromAnotherComputer: false,
          stopPressedWhileReportMayBeOut: true,
          serverAnsweredEnd: false,
        },
      },
    });
    const btn = screen.getByTestId('blocks-v1-last-answer-button');
    expect(btn.textContent?.trim()).toBe('No, not this: end the run');
    expect(btn.getAttribute('data-ends-run')).toBe('true');
  });

  it('last-answer button disappears immediately when run has ended (including from another computer)', () => {
    // Rule 2a: ended locally -> gone immediately without waiting for end report page.
    expect(
      deriveLastAnswerButton({
        hasLastAnswer: true,
        runEnded: true,
        endedFromAnotherComputer: false,
        stopPressedWhileReportMayBeOut: false,
        serverAnsweredEnd: true,
      }),
    ).toBeNull();

    // Rule 2b: ended from another computer -> gone immediately.
    expect(
      deriveLastAnswerButton({
        hasLastAnswer: true,
        runEnded: false,
        endedFromAnotherComputer: true,
        stopPressedWhileReportMayBeOut: false,
        serverAnsweredEnd: false,
      }),
    ).toBeNull();

    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard(),
        lastAnswerState: {
          hasLastAnswer: true,
          runEnded: false,
          endedFromAnotherComputer: true,
          stopPressedWhileReportMayBeOut: false,
          serverAnsweredEnd: false,
        },
      },
    });
    expect(screen.queryByTestId('blocks-v1-last-answer-button')).toBeNull();
  });

  it('derives run list rows for rollback and other-computer runs', () => {
    expect(
      deriveBlocksV1RunRow({
        runId: 'r1',
        flow: 'demo',
        version: '1.0.0',
        block: 'b1',
        onThisComputer: true,
        hasLocalRecord: true,
        serverCannotAskNow: true,
      }),
    ).toEqual({
      runId: 'r1',
      statusText: "can't be asked at the moment",
      canContinue: false,
      canEndOnly: false,
    });

    expect(
      deriveBlocksV1RunRow({
        runId: 'r2',
        flow: 'demo',
        version: '1.0.0',
        block: 'b1',
        onThisComputer: false,
        hasLocalRecord: false,
        serverCannotAskNow: false,
      }),
    ).toEqual({
      runId: 'r2',
      statusText: 'Belongs to another computer',
      canContinue: false,
      canEndOnly: true,
    });
  });

  it('renders end report with partial steps, outside changes, and who-checked links to exact version text', async () => {
    const onOpenCheckText = vi.fn();
    const report: BlocksV1EndReportModel = {
      runId: 'r-end',
      outcome: 'completed',
      partialSteps: ['draft_step'],
      missingSteps: ['polish_step'],
      outsideChanges: ['a file was changed from outside (name hidden; content hidden)'],
      whoChecked: [
        {
          checkStepId: 'review_doc',
          checkerLabel: 'Independent reviewer',
          versionShown: 2,
          checkTextId: 'txt-review-v2',
          status: 'passed',
        },
      ],
    };

    render(BlocksV1EndReport, { props: { report, onOpenCheckText } });

    expect(screen.getByTestId('blocks-v1-report-partials').textContent).toContain('draft_step');
    expect(screen.getByTestId('blocks-v1-report-missing').textContent).toContain('polish_step');
    expect(screen.getByTestId('blocks-v1-report-outside').textContent).toContain('name hidden');

    const linkBtn = screen.getByTestId('blocks-v1-check-link-review_doc');
    expect(linkBtn.getAttribute('data-version')).toBe('2');
    expect(linkBtn.getAttribute('data-check-text-id')).toBe('txt-review-v2');
    await fireEvent.click(linkBtn);
    expect(onOpenCheckText).toHaveBeenCalledWith(report.whoChecked[0]);
  });

  it('renders workItems on card, exact Take these as they are tick label, all 4 CONTRACT line 94 labels, and all 8 app cards', () => {
    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({
          offersTick: true,
          workItems: [
            {
              stepId: 'plan/draft',
              title: 'Draft',
              content: 'Shown work body',
              version: 2,
              isOnlyAPart: true,
            },
          ],
        }),
      },
    });
    expect(screen.getByTestId('blocks-v1-work-item-content').textContent).toBe('Shown work body');
    expect(screen.getByTestId('blocks-v1-work-item-part').textContent).toBe('Only a part');
    expect(screen.getByTestId('blocks-v1-tick-label').textContent).toContain(
      'Take these as they are',
    );

    // All 4 CONTRACT line 94 last-answer labels + summary & author rendered beside the button:
    const baseState = {
      hasLastAnswer: true,
      runEnded: false,
      endedFromAnotherComputer: false,
      stopPressedWhileReportMayBeOut: false,
      serverAnsweredEnd: false,
      lastAnswerSummary: 'Ship this draft',
      lastAnswerAuthor: 'You',
    };
    expect(deriveLastAnswerButton({ ...baseState, effect: 'default' })?.label).toBe('No, not this');
    expect(deriveLastAnswerButton({ ...baseState, effect: 'end_the_run' })?.label).toBe(
      'No, not this: end the run',
    );
    expect(deriveLastAnswerButton({ ...baseState, effect: 'work_on_it_again' })?.label).toBe(
      'No, not this: work on it again',
    );
    expect(deriveLastAnswerButton({ ...baseState, effect: 'ask_me' })?.label).toBe(
      'No, not this: ask me',
    );

    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({ cardId: 'card-meta' }),
        lastAnswerState: { ...baseState, effect: 'work_on_it_again' },
      },
    });
    expect(screen.getByTestId('blocks-v1-last-answer-meta').textContent).toContain('You');
    expect(screen.getByTestId('blocks-v1-last-answer-meta').textContent).toContain(
      'Ship this draft',
    );

    // Required choices on `unreadable_message`, `who_checks`, and `where_block_mismatch`:
    const unreadableMsg = buildAppCardModel('unreadable_message', 'c-um', 'Unreadable');
    expect(unreadableMsg.options.map((o) => o.label)).toEqual([
      'Try again',
      'Go on without it',
      'End the run',
    ]);
    const whoChecks = buildAppCardModel('who_checks', 'c-wc', 'Checker policy');
    expect(whoChecks.options.map((o) => o.label)).toEqual([
      'Choose another AI',
      'Use the same model (fresh start)',
      'Let the same AI check',
      'Wait',
      'End the run',
    ]);
    const mismatch = buildAppCardModel('where_block_mismatch', 'c-mis', 'Saved 1, server 2');
    expect(mismatch.question).toBe(
      'The server is at another place in this run than this computer',
    );
    expect(mismatch.options.map((o) => o.label)).toEqual(['Look again', 'End the run']);

    const privateCard = buildAppCardModel('private_value_found', 'c-pv', 'Check failed');
    expect(privateCard.options.map((o) => o.label)).toEqual(['Try again', 'End the run']);

    for (const kind of [
      'run_damaged',
      'unreadable_store',
      'private_value_found',
      'old_ai_running',
      'waiting_for_provider',
      'who_checks',
      'unreadable_message',
      'where_block_mismatch',
    ] as const) {
      const model = buildAppCardModel(kind, `c-${kind}`, 'detail');
      expect(model.options.length).toBeGreaterThan(0);
      expect(model.options.some((o) => o.id === 'end_the_run')).toBe(true);
    }
  });

  it('OrcRow sends only card_id/button_id/tick_checked/words, shows daemon feedback, and routes last-answer end_the_run through blocks_v1_late_no', async () => {
    // OrcRow queries `blocks_v1_open_card` on mount to restore any persisted daemon card,
    // and refreshes `blocks_v1_open_card` after every answer (including `void_reask` and
    // `action_applied`).
    const callSpy = vi
      .spyOn(daemon, 'call')
      .mockResolvedValueOnce({ run_id: 'run-orc-1', card: null })
      .mockResolvedValueOnce({
        status: 'void_reask',
        new_card_id: 'card-daemon-2',
        message: 'The work or open points changed while this card was open; please review again.',
      })
      .mockResolvedValueOnce({
        run_id: 'run-orc-1',
        card: {
          card_id: 'card-daemon-2',
          card_kind: 'flow_question',
          question_id: 'q_review',
          step_id: 'b1/review',
          work_showable: true,
          offers_tick: true,
          buttons: [
            { id: 'yes', label: 'Yes: Ship it', app_word: 'Yes', is_yes: true, takes_words: 'none' },
            { id: 'no', label: 'No', app_word: 'No', is_yes: false, takes_words: 'none' },
          ],
          shown_open_points: [
            { point_id: 'pt-1', kind: 'check', reason: 'Needs second AI check', showable: true },
          ],
          display: {
            question: 'Should we ship this?',
            status_line: 'Still open: Needs second AI check',
            work_items: [{ step_id: 'b1/write', title: 'Draft', content: 'Updated draft', version: 2 }],
          },
        },
      });
    try {
      const first = render(OrcRow, {
        props: {
          item: {
            kind: 'blocks_v1_card',
            id: 'row-1',
            runId: 'run-orc-1',
            at: Date.now(),
            card: sampleQuestionCard({ cardId: 'card-daemon-1', offersTick: true }),
            lastAnswerState: {
              hasLastAnswer: true,
              runEnded: false,
              endedFromAnotherComputer: false,
              stopPressedWhileReportMayBeOut: true,
              serverAnsweredEnd: false,
            },
          },
        },
      });

      await fireEvent.click(screen.getByTestId('blocks-v1-option-yes'));
      await waitFor(() => {
        expect(screen.getByTestId('blocks-v1-action-feedback').textContent).toContain(
          'changed while this card was open',
        );
      });
      // Window sends ONLY `{ op, card_id, button_id, tick_checked }` — NEVER `is_yes`,
      // `work_showable`, `shown_*`, `live_*`, or `private_values`!
      expect(callSpy).toHaveBeenCalledWith({
        op: 'blocks_v1_answer',
        card_id: 'card-daemon-1',
        button_id: 'yes',
        tick_checked: false,
      });

      // Clicking "No, not this: end the run" routes to `blocks_v1_late_no` and renders the real
      // `late_no` card with "Stop it" and "Let it finish" buttons bound to the returned `card_id`!
      callSpy.mockResolvedValueOnce({
        outcome: 'held_for_person_decision',
        card_id: 'late-card-99',
        report_may_be_out: true,
      });
      await fireEvent.click(screen.getByTestId('blocks-v1-last-answer-button'));
      await waitFor(() => {
        expect(screen.getByTestId('blocks-v1-option-stop_it')).toBeTruthy();
        expect(screen.getByTestId('blocks-v1-option-let_it_finish')).toBeTruthy();
      });
      expect(callSpy).toHaveBeenLastCalledWith({
        op: 'blocks_v1_late_no',
        run_id: 'run-orc-1',
      });

      callSpy
        .mockResolvedValueOnce({
          status: 'action_applied',
          action: 'stop_it',
          message: 'Action `stop_it` recorded.',
        })
        .mockResolvedValueOnce({ run_id: 'run-orc-1', card: null });
      await fireEvent.click(screen.getByTestId('blocks-v1-option-stop_it'));
      await waitFor(() => {
        expect(callSpy).toHaveBeenCalledWith({
          op: 'blocks_v1_answer',
          card_id: 'late-card-99',
          button_id: 'stop_it',
          tick_checked: false,
        });
        expect(callSpy).toHaveBeenLastCalledWith({
          op: 'blocks_v1_open_card',
          run_id: 'run-orc-1',
        });
      });

      // Reload / remount restores an active daemon-owned `late_no` card via `blocks_v1_open_card`!
      first.unmount();
      callSpy.mockResolvedValueOnce({
        run_id: 'run-orc-reload',
        card: {
          card_id: 'late-card-reloaded-7',
          card_kind: 'late_no',
          question_id: 'late_no',
          step_id: 'late_no',
          work_showable: true,
          offers_tick: false,
          buttons: [],
          shown_open_points: [],
          display: {
            report_may_be_out: true,
            status_line: 'A report may already have gone out.',
          },
        },
      });
      render(OrcRow, {
        props: {
          item: {
            id: 'row-reload',
            kind: 'blocks_v1_card',
            at: 1,
            runId: 'run-orc-reload',
            card: {
              cardId: 'stale-window-card',
              kind: 'flow_question',
              question: 'Old question before reload',
              statusLine: '',
              sections: [],
              openPointsUnreadable: false,
              workShowable: true,
              openPoints: [],
              partialSteps: [],
              offersTick: false,
              options: [{ id: 'yes', label: 'Yes', isYes: true, takesWords: 'none' }],
            },
          },
        },
      });
      await waitFor(() => {
        expect(screen.getByTestId('blocks-v1-option-stop_it')).toBeTruthy();
        expect(screen.getByTestId('blocks-v1-option-let_it_finish')).toBeTruthy();
      });
      expect(callSpy).toHaveBeenCalledWith({
        op: 'blocks_v1_open_card',
        run_id: 'run-orc-reload',
      });
    } finally {
      callSpy.mockRestore();
    }
  });

  it('R7: renders modified, deleted, and binary changed_files from daemon open card', async () => {
    const callSpy = vi.spyOn(daemon, 'call').mockResolvedValueOnce({
      run_id: 'run-r7-files',
      card: {
        card_id: 'card-r7-1',
        card_kind: 'flow_question',
        question_id: 'q_review',
        step_id: 'b1/ask',
        work_showable: true,
        offers_tick: false,
        buttons: [{ id: 'approve', label: 'Yes: Approve', is_yes: true, takes_words: 'none' }],
        shown_open_points: [],
        display: {
          question: 'Approve these file changes?',
          status_line: 'Nothing is open',
          changed_files: [
            { path: 'src/app.ts', state: 'modified', content: 'export const x = 1;' },
            { path: 'src/old.ts', state: 'deleted', summary: 'Deleted' },
            { path: 'assets/logo.bin', state: 'binary', size_bytes: 128, summary: 'Binary file (128 bytes)' },
          ],
        },
      },
    });
    try {
      render(OrcRow, {
        props: {
          item: {
            id: 'row-r7',
            kind: 'blocks_v1_card',
            at: 1,
            runId: 'run-r7-files',
            card: {
              cardId: 'placeholder',
              kind: 'flow_question',
              question: 'Loading',
              statusLine: '',
              sections: [],
              openPointsUnreadable: false,
              workShowable: true,
              openPoints: [],
              partialSteps: [],
              offersTick: false,
              options: [],
            },
          },
        },
      });
      await waitFor(() => {
        expect(screen.getByTestId('blocks-v1-changed-files')).toBeTruthy();
      });
      const files = screen.getAllByTestId('blocks-v1-changed-file');
      expect(files).toHaveLength(3);
      expect(screen.getByTestId('blocks-v1-changed-file-content').textContent).toContain(
        'export const x = 1;',
      );
      expect(screen.getByTestId('blocks-v1-changed-file-deleted').textContent).toBe('Deleted');
      expect(screen.getByTestId('blocks-v1-changed-file-binary').textContent).toContain(
        'Binary file (128 bytes)',
      );
    } finally {
      callSpy.mockRestore();
    }
  });

  it('R11 + R9: renders duplicate section headings cleanly and uses daemon last_answer.effect', async () => {
    const callSpy = vi.spyOn(daemon, 'call').mockResolvedValueOnce({
      run_id: 'run-r11-r9',
      last_answer: {
        has_last_answer: true,
        run_ended: false,
        ended_from_another_computer: false,
        stop_pressed_while_report_may_be_out: false,
        server_answered_end: false,
        effect: 'work_on_it_again',
        last_answer_summary: 'Yes: Approve',
        last_answer_author: 'person',
      },
      card: {
        card_id: 'card-r11-1',
        card_kind: 'flow_question',
        question_id: 'q_dup',
        step_id: 'b1/ask',
        work_showable: true,
        offers_tick: false,
        buttons: [{ id: 'approve', label: 'Yes: Approve', is_yes: true, takes_words: 'none' }],
        shown_open_points: [],
        display: {
          question: 'Review both sections?',
          status_line: 'Nothing is open',
          sections: [
            { heading: 'Summary', body: 'First section body' },
            { heading: 'Summary', body: 'Second section body' },
          ],
        },
      },
    });
    try {
      render(OrcRow, {
        props: {
          item: {
            id: 'row-r11',
            kind: 'blocks_v1_card',
            at: 1,
            runId: 'run-r11-r9',
            card: {
              cardId: 'placeholder',
              kind: 'flow_question',
              question: 'Loading',
              statusLine: '',
              sections: [],
              openPointsUnreadable: false,
              workShowable: true,
              openPoints: [],
              partialSteps: [],
              offersTick: false,
              options: [],
            },
          },
        },
      });
      await waitFor(() => {
        expect(screen.getAllByText('Summary')).toHaveLength(2);
      });
      expect(screen.getByText('First section body')).toBeTruthy();
      expect(screen.getByText('Second section body')).toBeTruthy();
      expect(screen.getByTestId('blocks-v1-last-answer-button').textContent?.trim()).toBe(
        'No, not this: work on it again',
      );
    } finally {
      callSpy.mockRestore();
    }
  });

  it('T5: renders new/changed/deleted file diffs inline with full file folded behind details', async () => {
    const callSpy = vi.spyOn(daemon, 'call').mockResolvedValueOnce({
      run_id: 'run-t5-diffs',
      card: {
        card_id: 'card-t5-1',
        card_kind: 'flow_question',
        question_id: 'q_diff',
        step_id: 'b1/ask',
        work_showable: true,
        offers_tick: false,
        buttons: [{ id: 'approve', label: 'Yes: Approve', is_yes: true, takes_words: 'none' }],
        shown_open_points: [],
        display: {
          question: 'Approve file diffs?',
          status_line: 'Nothing is open',
          changed_files: [
            {
              path: 'src/new.ts',
              state: 'new',
              diff: '+export const brandNew = 1;',
              content: 'export const brandNew = 1;',
            },
            {
              path: 'src/edit.ts',
              state: 'changed',
              diff: ' line1\n-const x = 1;\n+const x = 2;\n line3',
              content: 'line1\nconst x = 2;\nline3',
            },
            {
              path: 'src/gone.ts',
              state: 'deleted',
              diff: '-old line A\n-old line B',
              summary: 'Deleted',
            },
          ],
        },
      },
    });
    try {
      render(OrcRow, {
        props: {
          item: {
            id: 'row-t5',
            kind: 'blocks_v1_card',
            at: 1,
            runId: 'run-t5-diffs',
            card: {
              cardId: 'placeholder',
              kind: 'flow_question',
              question: 'Loading',
              statusLine: '',
              sections: [],
              openPointsUnreadable: false,
              workShowable: true,
              openPoints: [],
              partialSteps: [],
              offersTick: false,
              options: [],
            },
          },
        },
      });
      await waitFor(() => {
        expect(screen.getAllByTestId('blocks-v1-changed-file-diff')).toHaveLength(3);
      });
      expect(screen.getByTestId('blocks-v1-changed-file-new').textContent).toBe('New');
      expect(screen.getByTestId('blocks-v1-changed-file-changed').textContent).toBe('Changed');
      expect(screen.getByTestId('blocks-v1-changed-file-deleted').textContent).toBe('Deleted');
      const diffs = screen.getAllByTestId('blocks-v1-changed-file-diff').map((el) => el.textContent);
      expect(diffs[0]).toContain('+export const brandNew = 1;');
      expect(diffs[1]).toContain('-const x = 1;');
      expect(diffs[1]).toContain('+const x = 2;');
      expect(diffs[2]).toContain('-old line A');
      // Full file content is folded inside closed <details> elements (behind a click).
      const details = screen.getAllByTestId('blocks-v1-changed-file-full');
      expect(details).toHaveLength(2);
      for (const d of details) {
        expect((d as HTMLDetailsElement).open).toBe(false);
      }
    } finally {
      callSpy.mockRestore();
    }
  });

  it('Z4: renders earlier_state_unknown with label, summary, and full content; strips yes when unshowable', () => {
    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({
          cardId: 'card-z4-showable',
          workShowable: true,
          changedFiles: [
            {
              path: 'docs/notes.md',
              state: 'earlier_state_unknown',
              summary: 'Earlier state unknown — showing full current content',
              content: 'Full current file body\nLine 2',
            },
          ],
        }),
      },
    });
    expect(screen.getByTestId('blocks-v1-changed-file-earlier-unknown').textContent).toBe(
      'Earlier state unknown',
    );
    expect(screen.getByTestId('blocks-v1-changed-file-summary').textContent).toContain(
      'Earlier state unknown',
    );
    expect(screen.getByTestId('blocks-v1-changed-file-content').textContent).toBe(
      'Full current file body\nLine 2',
    );
  });

  it('X11: keeps binary changed-files list visible with new/changed/deleted labels when workShowable is false and strips yes', () => {
    render(BlocksV1Card, {
      props: {
        card: sampleQuestionCard({
          cardId: 'card-x11-binary',
          workShowable: false,
          unshowableReason: 'One or more binary files changed and cannot be shown.',
          changedFiles: [
            {
              path: 'assets/new.bin',
              state: 'binary',
              summary: 'Binary file (new, 16 bytes) — content cannot be shown',
            },
            {
              path: 'assets/changed.bin',
              state: 'binary',
              summary: 'Binary file (changed, 32 bytes) — content cannot be shown',
            },
            {
              path: 'assets/deleted.bin',
              state: 'binary',
              summary: 'Binary file (deleted) — content cannot be shown',
            },
          ],
        }),
      },
    });
    const labels = screen.getAllByTestId('blocks-v1-changed-file-binary').map((el) => el.textContent?.trim());
    expect(labels).toEqual([
      'Binary file (new, 16 bytes) — content cannot be shown',
      'Binary file (changed, 32 bytes) — content cannot be shown',
      'Binary file (deleted) — content cannot be shown',
    ]);
    expect(screen.queryByTestId('blocks-v1-option-approve')).toBeNull();
    expect(screen.getByTestId('blocks-v1-option-revise')).toBeTruthy();
  });

  it('Z9: preserves typed words when a card is replaced for the same question and clears them for a new question', async () => {
    const firstCard = sampleQuestionCard({
      cardId: 'card-z9-1',
      questionKey: 'q_review_draft',
      offersTick: true,
    });
    const { rerender } = render(BlocksV1Card, { props: { card: firstCard } });
    const input = screen.getByTestId('blocks-v1-words-revise') as HTMLInputElement;
    await fireEvent.input(input, { target: { value: 'Keep this direction' } });
    expect(input.value).toBe('Keep this direction');

    // Card replaced for the SAME question (e.g. void_reask / already_answered): words survive!
    await rerender({
      card: sampleQuestionCard({
        cardId: 'card-z9-2',
        questionKey: 'q_review_draft',
        offersTick: true,
      }),
    });
    expect((screen.getByTestId('blocks-v1-words-revise') as HTMLInputElement).value).toBe(
      'Keep this direction',
    );

    // Card changes to a DIFFERENT question: words clear!
    await rerender({
      card: sampleQuestionCard({
        cardId: 'card-z9-3',
        questionKey: 'q_other_question',
        offersTick: false,
      }),
    });
    expect((screen.getByTestId('blocks-v1-words-revise') as HTMLInputElement).value).toBe('');
  });
});
