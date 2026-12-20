import type { WorkflowRunState } from "../ipc/types";

/**
 * The status flow's definition ids: `status.report`, the shared flow (tammad
 * `status_answer::DEFINITION_ID`), and its earlier ids, which still name runs recorded before it.
 */
export const STATUS_ANSWER_DEFINITIONS: readonly string[] = ["status.report", "status-answer", "adl.status-answer"];

/**
 * A status check reads how the work stands; it is not work. The Overview, the project's status
 * and its current task all leave it out.
 */
export function isStatusAnswerRun(run: Pick<WorkflowRunState, "definitionId">): boolean {
  return run.definitionId !== null && STATUS_ANSWER_DEFINITIONS.includes(run.definitionId);
}
