import type { LawhDecision } from "../ipc/types";

/**
 * The decision cards the right pane shows, focused card first, then open cards, newest first.
 *
 * A card shows while it is open, when it belongs to the active project, or when it is the one
 * asked for. An answered "Not done" card is closed (TAM-88): the person chose how the run goes
 * on, so it leaves the pane instead of staying there locked with its old choices. So does an
 * answered clarification ("Open points in the requirements"): once answered the run goes on
 * to plan and implement, and the locked card would sit beside work it no longer gates
 * (v0.1.51 gridcalc-sort, screenshot 0098). Both stay in the Reading Room's history, and
 * still show when they are the card asked for.
 */
export function paneDecisions(decisions: readonly LawhDecision[], activeProjectId: string | null, focus: string | null): LawhDecision[] {
  return decisions
    .filter((d) => d.id === focus || (d.status === "pending" ? true : d.projectId === activeProjectId && !d.notDone && d.taskKind !== "clarification"))
    .slice()
    .sort((a, b) => (a.id === focus ? -1 : b.id === focus ? 1 : a.status === b.status ? b.at - a.at : a.status === "pending" ? -1 : 1));
}
