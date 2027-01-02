/**
 * Pure mappers from daemon `blocks_v1.open_card` / `blocks_v1.list` responses into
 * `BlocksV1CardModel`, `LastAnswerButtonState`, and `BlocksV1CardItem` entries for the window.
 */
import type { BlocksV1CardItem, BlocksV1EndReportItem } from "../ipc/types";
import type {
  BlocksV1CardKind,
  BlocksV1CardModel,
  BlocksV1ChangedFile,
  BlocksV1EndReportModel,
  BlocksV1WorkItem,
  LastAnswerButtonState,
  WhoCheckedLink,
} from "./blocks-v1";

export function mapDaemonLastAnswer(raw: unknown): LastAnswerButtonState | null {
  if (!raw || typeof raw !== "object") return null;
  const la = raw as {
    has_last_answer?: boolean;
    run_ended?: boolean;
    ended_from_another_computer?: boolean;
    stop_pressed_while_report_may_be_out?: boolean;
    server_answered_end?: boolean;
    effect?: string;
    last_answer_summary?: string | null;
    last_answer_author?: string | null;
  };
  if (typeof la.has_last_answer !== "boolean") return null;
  const effect =
    la.effect === "end_the_run" || la.effect === "work_on_it_again" || la.effect === "ask_me"
      ? la.effect
      : "default";
  return {
    hasLastAnswer: la.has_last_answer,
    runEnded: Boolean(la.run_ended),
    endedFromAnotherComputer: Boolean(la.ended_from_another_computer),
    stopPressedWhileReportMayBeOut: Boolean(la.stop_pressed_while_report_may_be_out),
    serverAnsweredEnd: Boolean(la.server_answered_end),
    effect,
    ...(typeof la.last_answer_summary === "string" && la.last_answer_summary.length > 0
      ? { lastAnswerSummary: la.last_answer_summary }
      : {}),
    ...(typeof la.last_answer_author === "string" && la.last_answer_author.length > 0
      ? {
          lastAnswerAuthor:
            la.last_answer_author === "person" ? "You" : la.last_answer_author,
        }
      : {}),
  };
}

export function mapDaemonOpenCard(raw: unknown): BlocksV1CardModel | null {
  if (!raw || typeof raw !== "object") return null;
  const c = raw as {
    card_id?: string;
    card_kind?: string;
    question_id?: string;
    step_id?: string;
    work_showable?: boolean;
    offers_tick?: boolean;
    buttons?: {
      id: string;
      label?: string;
      app_word?: string;
      is_yes: boolean;
      takes_words?: string;
    }[];
    shown_open_points?: {
      point_id: string;
      kind: string;
      reason?: string;
      showable?: boolean;
    }[];
    display?: {
      title?: string;
      question?: string;
      status_line?: string;
      more?: string;
      report_may_be_out?: boolean;
      sections?: { heading: string; body: string }[];
      buttons?: { id: string; label: string; is_yes?: boolean; takes_words?: string }[];
      work_items?: {
        step_id: string;
        title?: string;
        content: string;
        version: number;
        is_only_a_part?: boolean;
      }[];
      changed_files?: {
        path: string;
        state?: string;
        diff?: string;
        content?: string;
        summary?: string;
        size_bytes?: number;
      }[];
      not_made_steps?: string[];
      open_points?: { point_id: string; kind: string; reason?: string; showable?: boolean }[];
      partial_steps?: string[];
      reason?: string;
      unshowable_reason?: string;
    };
  };
  if (typeof c.card_id !== "string") return null;
  const display = c.display ?? {};
  if (c.card_kind === "late_no") {
    const reportOut = Boolean(display.report_may_be_out);
    return {
      cardId: c.card_id,
      kind: "late_no",
      question: reportOut
        ? "The report may already have gone out. What do you want to do?"
        : "Work has already begun. What do you want to do?",
      statusLine:
        typeof display.status_line === "string"
          ? display.status_line
          : reportOut
            ? "The report may already be with the server. Stop it ends the run."
            : "Nothing new will start until you choose.",
      sections: [],
      openPointsUnreadable: false,
      workShowable: true,
      openPoints: [],
      partialSteps: [],
      offersTick: false,
      options: [
        {
          id: "stop_it",
          label: reportOut ? "Stop it — end the run" : "Stop it",
          isYes: false,
          takesWords: "none",
        },
        { id: "let_it_finish", label: "Let it finish", isYes: false, takesWords: "none" },
      ],
    };
  }
  const displayButtonsById = new Map(
    (Array.isArray(display.buttons) ? display.buttons : []).map((b) => [b.id, b]),
  );
  const opts =
    Array.isArray(c.buttons) && c.buttons.length > 0
      ? c.buttons.map((b) => {
          const disp = displayButtonsById.get(b.id);
          const label =
            (typeof b.label === "string" && b.label.length > 0 && b.label) ||
            (typeof disp?.label === "string" && disp.label.length > 0 && disp.label) ||
            (typeof b.app_word === "string" && b.app_word.length > 0 && b.app_word) ||
            b.id;
          return {
            id: b.id,
            label,
            isYes: Boolean(b.is_yes),
            takesWords: (b.takes_words === "must_be_filled" || b.takes_words === "may_stay_empty"
              ? b.takes_words
              : "none") as "none" | "may_stay_empty" | "must_be_filled",
          };
        })
      : Array.isArray(display.buttons)
        ? display.buttons.map((b) => ({
            id: b.id,
            label: b.label,
            isYes: Boolean(b.is_yes),
            takesWords: (b.takes_words === "must_be_filled" || b.takes_words === "may_stay_empty"
              ? b.takes_words
              : "none") as "none" | "may_stay_empty" | "must_be_filled",
          }))
        : [];
  const displayPointsById = new Map(
    (Array.isArray(display.open_points) ? display.open_points : []).map((p) => [p.point_id, p]),
  );
  const mappedWorkItems: BlocksV1WorkItem[] = [
    ...(Array.isArray(display.work_items)
      ? display.work_items.map((w) => ({
          stepId: w.step_id,
          title: w.title || w.step_id,
          content: w.content,
          version: w.version,
          ...(w.is_only_a_part ? { isOnlyAPart: true } : {}),
        }))
      : []),
    ...(Array.isArray(display.not_made_steps)
      ? display.not_made_steps.map((stepId) => ({
          stepId,
          title: `${stepId} (not made)`,
          content: "Not made yet in this run.",
          version: 0,
        }))
      : []),
  ];
  const mappedChangedFiles: BlocksV1ChangedFile[] = Array.isArray(display.changed_files)
    ? display.changed_files
        .filter((f) => typeof f?.path === "string" && f.path.length > 0)
        .map((f) => {
          const state =
            f.state === "new" ||
            f.state === "changed" ||
            f.state === "deleted" ||
            f.state === "binary" ||
            f.state === "earlier_state_unknown"
              ? f.state
              : "changed";
          return {
            path: f.path,
            state,
            ...(typeof f.diff === "string" ? { diff: f.diff } : {}),
            ...(typeof f.content === "string" ? { content: f.content } : {}),
            ...(typeof f.summary === "string" ? { summary: f.summary } : {}),
            ...(typeof f.size_bytes === "number" ? { sizeBytes: f.size_bytes } : {}),
          };
        })
    : [];
  const questionText =
    (typeof display.question === "string" && display.question) ||
    (typeof display.title === "string" && display.title) ||
    c.question_id ||
    "";
  const questionKey =
    (typeof c.question_id === "string" && c.question_id.length > 0 && c.question_id) ||
    (typeof c.step_id === "string" && c.step_id.length > 0 && c.step_id) ||
    questionText;
  return {
    cardId: c.card_id,
    questionKey,
    kind: (c.card_kind as BlocksV1CardKind) ?? "flow_question",
    question: questionText,
    statusLine:
      (typeof display.status_line === "string" && display.status_line) ||
      (typeof display.reason === "string" && display.reason) ||
      "",
    ...(typeof display.more === "string" ? { more: display.more } : {}),
    ...(typeof display.unshowable_reason === "string" && display.unshowable_reason.length > 0
      ? { unshowableReason: display.unshowable_reason }
      : {}),
    ...(mappedWorkItems.length > 0 ? { workItems: mappedWorkItems } : {}),
    ...(mappedChangedFiles.length > 0 ? { changedFiles: mappedChangedFiles } : {}),
    sections: Array.isArray(display.sections)
      ? display.sections.map((s) => ({
          heading: s.heading,
          body: s.body,
          sourceStep: c.step_id ?? "",
        }))
      : [],
    openPointsUnreadable: false,
    workShowable: c.work_showable !== false,
    openPoints: Array.isArray(c.shown_open_points)
      ? c.shown_open_points.map((p) => {
          const disp = displayPointsById.get(p.point_id);
          return {
            pointId: p.point_id,
            reason:
              (typeof p.reason === "string" && p.reason.length > 0 && p.reason) ||
              (typeof disp?.reason === "string" && disp.reason.length > 0 && disp.reason) ||
              p.kind,
            showable: p.showable !== false && disp?.showable !== false,
          };
        })
      : [],
    partialSteps: Array.isArray(display.partial_steps) ? display.partial_steps : [],
    offersTick: Boolean(c.offers_tick),
    options: opts,
  };
}

export interface DaemonBlocksV1EndReport {
  run_id?: string;
  outcome?: string;
  partial_steps?: string[];
  missing_steps?: string[];
  outside_changes?: string[];
  who_checked?: {
    check_step_id?: string;
    checkStepId?: string;
    checker_label?: string;
    checkerLabel?: string;
    version_shown?: number;
    versionShown?: number;
    check_text_id?: string;
    checkTextId?: string;
    status?: string;
  }[];
  checks?: {
    check_step_id?: string;
    checker_label?: string;
    checked_by?: string;
    version_shown?: number;
    checked_version?: number;
    check_text_id?: string;
    status?: string;
  }[];
  seen?: boolean;
}

export interface DaemonBlocksV1ListRun {
  run_id: string;
  local_state?: string;
  display_status?: string;
  updated_at?: string;
  project_id?: string | null;
  open_card?: ({ created_at?: string } & Record<string, unknown>) | null;
  end_report?: DaemonBlocksV1EndReport | null;
  last_answer?: unknown;
  waiting_reason?: string | null;
  draft_message?: string | null;
}

function mapDaemonEndReport(
  runId: string,
  raw: DaemonBlocksV1EndReport,
): BlocksV1EndReportModel {
  const rawWho = Array.isArray(raw.who_checked)
    ? raw.who_checked
    : Array.isArray(raw.checks)
      ? raw.checks
      : [];
  const whoChecked: WhoCheckedLink[] = rawWho
    .filter((w) => w && typeof w === "object")
    .map((w) => {
      const status =
        w.status === "passed" || w.status === "not_good" || w.status === "not_done"
          ? w.status
          : "not_done";
      const checkStepId = String(
        ("checkStepId" in w ? w.checkStepId : undefined) ?? w.check_step_id ?? "",
      );
      const versionShown = Number(
        ("versionShown" in w ? w.versionShown : undefined) ??
          w.version_shown ??
          ("checked_version" in w ? w.checked_version : undefined) ??
          1,
      );
      const checkerLabel = String(
        ("checkerLabel" in w ? w.checkerLabel : undefined) ??
          w.checker_label ??
          ("checked_by" in w ? w.checked_by : undefined) ??
          "Checker",
      );
      return {
        checkStepId,
        checkerLabel,
        versionShown,
        checkTextId: String(
          ("checkTextId" in w ? w.checkTextId : undefined) ??
            w.check_text_id ??
            `${checkStepId}:v${versionShown}`,
        ),
        status,
      };
    });
  return {
    runId: typeof raw.run_id === "string" && raw.run_id.length > 0 ? raw.run_id : runId,
    outcome: typeof raw.outcome === "string" && raw.outcome.length > 0 ? raw.outcome : "ended",
    partialSteps: Array.isArray(raw.partial_steps) ? raw.partial_steps : [],
    missingSteps: Array.isArray(raw.missing_steps) ? raw.missing_steps : [],
    outsideChanges: Array.isArray(raw.outside_changes) ? raw.outside_changes : [],
    whoChecked,
  };
}

function parseTimestampMs(raw: unknown, fallback: number): number {
  if (typeof raw === "string" && raw.length > 0) {
    const parsed = Date.parse(raw);
    if (Number.isFinite(parsed)) return parsed;
  }
  return fallback;
}

/**
 * Converts a `blocks_v1.list` daemon response into `BlocksV1CardItem | BlocksV1EndReportItem`
 * entries for `projectId`.
 * Runs without a `project_id` are shown on any open project thread so they are never stranded.
 */
export function mapBlocksV1ListToCardItems(
  runs: readonly DaemonBlocksV1ListRun[],
  projectId: string | null | undefined,
  now = Date.now(),
): (BlocksV1CardItem | BlocksV1EndReportItem)[] {
  const out: (BlocksV1CardItem | BlocksV1EndReportItem)[] = [];
  for (const run of runs) {
    if (!run || typeof run.run_id !== "string" || run.run_id.length === 0) continue;
    const runProject =
      typeof run.project_id === "string" && run.project_id.trim().length > 0
        ? run.project_id.trim()
        : null;
    if (projectId && runProject && runProject !== projectId) continue;
    const lastAnswerState = mapDaemonLastAnswer(run.last_answer) ?? undefined;
    if (!run.open_card) {
      // Unseen end report for any ended run (done, stopped, refused, broken off).
      if (run.end_report && typeof run.end_report === "object" && run.end_report.seen !== true) {
        const at = parseTimestampMs(run.updated_at, now);
        out.push({
          kind: "blocks_v1_end_report",
          id: `blocks_v1:${run.run_id}:end_report`,
          runId: run.run_id,
          report: mapDaemonEndReport(run.run_id, run.end_report),
          at,
        });
      }
      // BB8: after a run ends, surface any saved `draft_message` (messages written while the
      // final report was in flight) in the window without auto-starting a new run.
      const draft =
        run.local_state === "ended" && typeof run.draft_message === "string"
          ? run.draft_message.trim()
          : "";
      if (draft.length > 0) {
        const at = parseTimestampMs(run.updated_at, now);
        out.push({
          kind: "blocks_v1_card",
          id: `blocks_v1:${run.run_id}:draft_message`,
          runId: run.run_id,
          card: {
            cardId: `draft_message:${run.run_id}`,
            kind: "flow_question",
            question: "Saved message from after this run ended",
            statusLine: draft,
            sections: [],
            openPointsUnreadable: false,
            workShowable: true,
            openPoints: [],
            partialSteps: [],
            offersTick: false,
            options: [],
          },
          ...(lastAnswerState ? { lastAnswerState } : {}),
          at,
        });
        continue;
      }
      if (run.end_report && typeof run.end_report === "object" && run.end_report.seen !== true) {
        continue;
      }
      // BB2: surface any active waiting_reason in the window even when no card is open.
      const wait =
        typeof run.waiting_reason === "string" ? run.waiting_reason.trim() : "";
      if (wait.length === 0) continue;
      const at = parseTimestampMs(run.updated_at, now);
      out.push({
        kind: "blocks_v1_card",
        id: `blocks_v1:${run.run_id}:waiting`,
        runId: run.run_id,
        card: {
          cardId: `waiting:${run.run_id}`,
          kind: "waiting_for_provider",
          question: "Waiting to continue",
          statusLine: wait,
          sections: [],
          openPointsUnreadable: false,
          workShowable: true,
          openPoints: [],
          partialSteps: [],
          offersTick: false,
          options: [],
        },
        ...(lastAnswerState ? { lastAnswerState } : {}),
        at,
      });
      continue;
    }
    const card = mapDaemonOpenCard(run.open_card);
    if (!card) continue;
    const at = parseTimestampMs(
      run.open_card.created_at,
      parseTimestampMs(run.updated_at, now),
    );
    out.push({
      kind: "blocks_v1_card",
      id: `blocks_v1:${run.run_id}:${card.cardId}`,
      runId: run.run_id,
      card,
      ...(lastAnswerState ? { lastAnswerState } : {}),
      at,
    });
  }
  return out;
}
