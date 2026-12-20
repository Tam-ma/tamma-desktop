import type { WorkflowRunState } from "../ipc/types";

/** The `status-answer` flow's definition ids (tammad `status_answer::DEFINITION_ID` and its alias). */
/** `status.report` is the shared flow; the older ids still name runs recorded before it. */
export const STATUS_ANSWER_DEFINITIONS: readonly string[] = ["status.report", "status-answer", "adl.status-answer"];

/**
 * A status check reads how the work stands; it is not work. The Overview, the project's status
 * and its current task all leave it out.
 */
export function isStatusAnswerRun(run: Pick<WorkflowRunState, "definitionId">): boolean {
  return run.definitionId !== null && STATUS_ANSWER_DEFINITIONS.includes(run.definitionId);
}
