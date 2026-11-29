/**
 * Versioned relay privacy statement (AC12). Mobile Settings renders this
 * (served at `GET /v1/privacy`); `apps/relay/PRIVACY.md` is the human-readable
 * twin and a test keeps the two in sync. Wording rule: never overstate — list
 * what the relay *can* observe as plainly as what it cannot.
 */
export const PRIVACY_STATEMENT = Object.freeze({
  version: "1.0.0",
  effective: "2026-11-28",
  summary:
    "The relay passes end-to-end encrypted frames between your devices and your host. It can see timing, sizes and counts, but not what you send.",
  canSee: Object.freeze([
    "When your host and devices connect and disconnect, and from which network address.",
    "The size and timing of every encrypted frame.",
    "Counts: frames, bytes, queue depth and wake triggers per host.",
    "Opaque routing handles: host id, device ids, command ids and dedupe keys.",
    "Whether a frame is a command, prompt, webhook, response, event, stream or pairing frame, and whether it may be held.",
    "Public key thumbprints used to check device proofs.",
  ]),
  cannotSee: Object.freeze([
    "Prompts, code, diffs, terminal output, file names or repository names.",
    "Approval decisions, comments or credentials.",
    "Notification text: wake triggers carry only an opaque wake code.",
  ]),
  retention: Object.freeze([
    "Encrypted frames held for an offline host are kept for at most 24 hours, then deleted and reported as expired.",
    "Delivered frames are deleted as soon as the host acknowledges them; small receipts remain for up to 24 hours so retries are not delivered twice.",
    "Expiry and refusal receipts are deleted 24 hours after your device acknowledges them, and after 7 days at most.",
  ]),
  limits: Object.freeze([
    "The relay can delay, drop or reorder traffic; your devices detect tampering but cannot prevent an outage.",
    "Metadata above is visible to the relay operator (you, if self-hosted) and to Cloudflare as the hosting provider.",
    "Anything already shown on a device stays on that device after it is revoked.",
  ]),
});

export type PrivacyStatement = typeof PRIVACY_STATEMENT;
