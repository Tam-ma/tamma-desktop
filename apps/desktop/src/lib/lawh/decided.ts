import { i18n } from "../i18n/i18n.svelte";
import type { DecisionOption, LawhDecision } from "../ipc/types";

/**
 * How an option reads on a decision card: a plan question's "Request revision" is offered as
 * "Reply and continue", and a clarification's as "Reply in your own words". Once the decision
 * is locked, the card names the same choice the person pressed, never the wire option's label.
 */
export function optionLabel(decision: LawhDecision, option: DecisionOption): string {
  if (option.id === "request_revision") {
    if (decision.escalation?.question) return i18n.t("decision.escalation.reply");
    if (decision.taskKind === "clarification" && decision.questions?.length) return i18n.t("decision.clarifyReply");
  }
  return option.label;
}

/**
 * What a decision's row in the thread says once it is closed: the choice the person made, or
 * "Closed" when it ended with none (cancelled or withdrawn). `null` while it is still open.
 */
export function decidedRowLabel(decision: LawhDecision): string | null {
  if (decision.status !== "decided") return null;
  const choice = decidedChoiceLabel(decision);
  return choice ? i18n.t("decision.decidedChoice", { choice }) : i18n.t("decision.closed");
}

/** The locked choice, as the card named it, or `null` while the decision is open. */
function decidedChoiceLabel(decision: LawhDecision): string | null {
  if (decision.status !== "decided" || !decision.lockedOption) return null;
  const option = decision.options.find((o) => o.id === decision.lockedOption);
  return option ? optionLabel(decision, option) : null;
}
