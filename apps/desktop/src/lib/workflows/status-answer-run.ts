import type { WorkflowRunState } from "../ipc/types";

/** The `status-answer` flow's definition ids (tammad `status_answer::DEFINITION_ID` and its alias). */
export const STATUS_ANSWER_DEFINITIONS: readonly string[] = ["status-answer", "adl.status-answer"];

/**
 * A status check reads how the work stands; it is not work. The Overview, the project's status
 * and its current task all leave it out.
 */
// switch to the run marker from fix/status-checks-out-of-orc-prompt
export function isStatusAnswerRun(run: Pick<WorkflowRunState, "definitionId">): boolean {
  return run.definitionId !== null && STATUS_ANSWER_DEFINITIONS.includes(run.definitionId);
}
