/**
 * Single entry point for resuming an escalated ("Needs you") workflow run.
 *
 * - Local workflows resume immediately via `daemon.answerDecision` (`task.respond`).
 * - Tamma AI runs do not yet expose a server `respond` endpoint; once the server adds one,
 *   wire it here so every UI surface shares one resume path.
 */
import { i18n } from "../i18n/i18n.svelte";
import { daemon, type DecisionAnswerResult } from "../stores/daemon.svelte";

export type EscalatedRunTarget =
  | {
      kind: "local";
      decisionId: string;
      optionId: string;
      notes?: string;
      idempotencyKey?: string;
      /** A clarity check's answers, sent with `accept`. */
      answers?: { questionId: string; answer: string }[];
    }
  | {
      kind: "tamma_ai";
      runId: string;
      optionId?: string;
      notes?: string;
    };

export interface EscalatedRunResumeResult {
  supported: boolean;
  state: DecisionAnswerResult["state"] | "unsupported";
  settled?: boolean;
  code?: string;
  reason?: string;
}

export async function resumeEscalatedRun(target: EscalatedRunTarget): Promise<EscalatedRunResumeResult> {
  if (target.kind === "local") {
    const result = await daemon.answerDecision(target.decisionId, target.optionId, {
      ...(target.notes ? { notes: target.notes } : {}),
      ...(target.idempotencyKey ? { idempotencyKey: target.idempotencyKey } : {}),
      ...(target.answers?.length ? { answers: target.answers } : {}),
    });
    return {
      supported: true,
      state: result.state,
      ...(result.settled !== undefined ? { settled: result.settled } : {}),
      ...(result.code ? { code: result.code } : {}),
      ...(result.reason ? { reason: result.reason } : {}),
    };
  }
  return {
    supported: false,
    state: "unsupported",
    reason: i18n.t("tammaAi.run.escalatedNotice"),
  };
}
