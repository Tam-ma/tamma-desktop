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

/** Refusals that name the limit the daemon sent with them, and their words without it. */
const LIMITED: Readonly<Record<string, MessageKey>> = {
  "CHAT.QUEUE.FULL": "chat.refused.fullAny",
  "CHAT.TEXT.TOO_LONG": "chat.refused.tooLongAny",
};

/** The refusal in the person's language; `fallback` when the daemon gave no known reason. */
export function refusalText(cause: unknown, fallback: string): string {
  const error = toTransportError(cause);
  const reason = REASONS[error.code];
  if (!reason) return startFailureMessage(cause, fallback);
  const without = LIMITED[error.code];
  if (!without) return i18n.t(reason);
  // The daemon's limit, never a copy kept here; Latin digits, grouped only in English.
  const limit = error.details?.["limit"];
  if (typeof limit !== "number" || !Number.isSafeInteger(limit) || limit < 1) return i18n.t(without);
  return i18n.t(reason, { limit: i18n.locale === "ar" ? String(limit) : limit.toLocaleString("en-US") });
}
