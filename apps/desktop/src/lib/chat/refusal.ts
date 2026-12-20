import { i18n } from "../i18n/i18n.svelte";
import type { MessageKey } from "../i18n/i18n.svelte";
import { startFailureMessage, toTransportError } from "../ipc/transport";

/** Why the daemon refused a chat message, or a change to a waiting one, by its stable code. */
const REASONS: Readonly<Record<string, MessageKey>> = {
  "CHAT.QUEUE.FULL": "chat.refused.full",
  "CHAT.TEXT.TOO_LONG": "chat.refused.tooLong",
  "CHAT.QUEUE.PICKED": "chat.refused.picked",
  "CHAT.QUEUE.READ": "chat.refused.read",
  "CHAT.QUEUE.REMOVED": "chat.refused.removed",
  "CHAT.QUEUE.PERSON_ONLY": "chat.refused.personOnly",
};

/** The refusal in the person's language; `fallback` when the daemon gave no known reason. */
export function refusalText(cause: unknown, fallback: string): string {
  const reason = REASONS[toTransportError(cause).code];
  return reason ? i18n.t(reason) : startFailureMessage(cause, fallback);
}
