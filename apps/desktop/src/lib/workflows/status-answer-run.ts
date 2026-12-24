import type { WorkflowRunState } from "../ipc/types";

/**
 * The `status-answer` flow's definition ids (tammad `status_answer::DEFINITION_ID` and its alias).
 * Read only for runs whose events predate the `status_check` mark (0.1.70 and earlier); every
 * newer run event carries the mark.
 */
export const STATUS_ANSWER_DEFINITIONS: readonly string[] = ["status-answer", "adl.status-answer"];

/**
 * A status check reads how the work stands; it is not work. The Overview, the project's status
 * and its current task all leave it out. The run's own mark says so (its flow's `status_check`,
 * the same mark that keeps it out of the Orchestrator's prompt); a run started before runs
 * carried the mark is known by its flow id.
 */
export function isStatusAnswerRun(run: Pick<WorkflowRunState, "definitionId" | "statusCheck">): boolean {
  if (run.statusCheck !== undefined) return run.statusCheck;
  return run.definitionId !== null && STATUS_ANSWER_DEFINITIONS.includes(run.definitionId);
}
