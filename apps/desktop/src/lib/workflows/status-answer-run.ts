import type { WorkflowRunState } from "../ipc/types";

/** The `status-answer` flow's definition ids (tammad `status_answer::DEFINITION_ID` and its alias). */
export const STATUS_ANSWER_DEFINITIONS: readonly string[] = ["status-answer", "adl.status-answer"];

/**
 * A status check reads how the work stands; it is not work. The Overview, the project's status
 * and its current task all leave it out.
 *
 * TODO: switch to the run marker ("keep out of the Orchestrator's context") that branch
 * fix/status-checks-out-of-orc-prompt adds, instead of the flow id.
 */
export function isStatusAnswerRun(run: Pick<WorkflowRunState, "definitionId">): boolean {
  return run.definitionId !== null && STATUS_ANSWER_DEFINITIONS.includes(run.definitionId);
}
