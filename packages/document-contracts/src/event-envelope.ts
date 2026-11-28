import { z } from "zod";
import { canonicalJson, utf8Encode } from "./canonical.js";
import { Seq, UtcTimestamp, Uuid, UuidV7, checkUnique, violation } from "./common.js";
import { MAX_EVENT_PAYLOAD_BYTES } from "./version.js";

/**
 * Canonical DCB event envelope (EVENT-SOURCING-AND-WORKFLOWS §1 storage layout).
 *
 * - `type` follows the `AGGREGATE.ACTION.STATUS` taxonomy, e.g. `DOCUMENT.VALIDATE.FAILED`.
 * - `seq` is the committed, monotonic (gaps legal) global position, serialized as a
 *   decimal string because it is a signed 64-bit value.
 * - `schemaVersion` versions the payload of this event type; `envelopeVersion`
 *   versions the envelope itself and changes only with a contract major.
 * - `tags` are the indexed DCB selectors (`event_tags`), sorted and unique.
 */
export const EventType = z
  .string()
  .max(128)
  .regex(/^[A-Z][A-Z0-9_]*\.[A-Z][A-Z0-9_]*\.[A-Z][A-Z0-9_]*$/, "must be AGGREGATE.ACTION.STATUS");

/** Well-known tag keys. Others are allowed when they follow the camelCase key form. */
export const STABLE_TAG_KEYS = ["issueId", "workflowId", "repoId", "providerInstanceId", "documentId"] as const;

export const EventTag = z.strictObject({
  key: z.string().regex(/^[a-z][A-Za-z0-9]{0,63}$/, "tag keys are camelCase"),
  value: z.string().min(1).max(256),
});
export type EventTag = z.infer<typeof EventTag>;

export const EventEnvelope = z
  .strictObject({
    envelopeVersion: z.literal(1),
    seq: Seq,
    eventId: Uuid,
    type: EventType,
    schemaVersion: z.number().int().min(1).max(65535),
    recordedAt: UtcTimestamp,
    correlationId: Uuid,
    causationId: Uuid.optional(),
    commandId: UuidV7.optional(),
    tags: z.array(EventTag).max(32),
    /** Event-type-specific payload; closed per type by that type's payload schema. */
    payload: z.record(z.string(), z.unknown()),
  })
  .superRefine((event, ctx) => {
    checkUnique(ctx, event.tags, (t) => `${t.key}=${t.value}`, "EVENT.DUPLICATE_TAG", (i) => ["tags", i]);
    event.tags.forEach((tag, i) => {
      const prev = event.tags[i - 1];
      if (prev && (prev.key > tag.key || (prev.key === tag.key && prev.value > tag.value))) {
        violation(ctx, "EVENT.TAGS_NOT_SORTED", "tags must be sorted by key then value", ["tags", i]);
      }
    });
    if (event.causationId !== undefined && event.causationId === event.eventId) {
      violation(ctx, "EVENT.SELF_CAUSATION", "an event cannot cause itself", ["causationId"], false);
    }
    let size = 0;
    try {
      size = utf8Encode(canonicalJson(event.payload)).length;
    } catch {
      violation(ctx, "EVENT.PAYLOAD_NOT_JSON", "payload must be plain JSON", ["payload"], false);
    }
    if (size > MAX_EVENT_PAYLOAD_BYTES) {
      violation(ctx, "EVENT.PAYLOAD_TOO_LARGE", `payload exceeds ${MAX_EVENT_PAYLOAD_BYTES} bytes`, ["payload"], false);
    }
  });
export type EventEnvelope = z.infer<typeof EventEnvelope>;

/** Splits an event type into its taxonomy parts. */
export function parseEventType(type: string): { aggregate: string; action: string; status: string } | undefined {
  if (!EventType.safeParse(type).success) return undefined;
  const [aggregate, action, status] = type.split(".") as [string, string, string];
  return { aggregate, action, status };
}

/**
 * Validates that a page of events is strictly increasing by `seq` (gaps legal),
 * as `event.query` / `sync.subscribe` consumers must assume.
 */
export function isMonotonic(events: readonly Pick<EventEnvelope, "seq">[]): boolean {
  for (let i = 1; i < events.length; i++) {
    if (BigInt(events[i]!.seq) <= BigInt(events[i - 1]!.seq)) return false;
  }
  return true;
}
