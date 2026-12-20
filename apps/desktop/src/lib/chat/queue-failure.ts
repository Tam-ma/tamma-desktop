import type { MessageKey } from "../i18n/i18n.svelte";

/** The daemon's code for a reply that was stopped (`TURN_CANCELLED`). */
export const STOPPED = "cancelled";

/** Why a queued message was not answered, by the daemon's code. */
const FAILURES: Readonly<Record<string, MessageKey>> = {
  quota_exhausted: "chat.queue.failure.usage",
  "provider_turn.waiting_for_limits": "chat.queue.failure.usage",
  providers_unavailable: "chat.queue.failure.noAccount",
  "provider_turn.no_ready_provider": "chat.queue.failure.noAccount",
  weaker_model_only: "chat.queue.failure.weaker",
  context_too_small: "chat.queue.failure.tooLong",
  disk_full: "chat.queue.failure.disk",
  [STOPPED]: "chat.queue.failure.stopped",
};

/** What to say for `failure`: never the daemon's own words, which are in one language only. */
export function failureKey(failure: string | null): MessageKey {
  return (failure && FAILURES[failure]) || "chat.queue.failure.other";
}
