# Tamma Relay Privacy Statement

Version: 1.0.0 · Effective: 2026-11-28

This is the human-readable twin of `PRIVACY_STATEMENT` in [`packages/saqr-protocol/src/privacy.ts`](../../packages/saqr-protocol/src/privacy.ts), which the relay serves at `GET /v1/privacy` and mobile Settings renders. A test keeps the two in sync. The rule for this text is to never overstate the guarantee.

The relay passes end-to-end encrypted frames between your devices and your host. It can see timing, sizes and counts, but not what you send.

## What the relay can see

- When your host and devices connect and disconnect, and from which network address.
- The size and timing of every encrypted frame.
- Counts: frames, bytes, queue depth and wake triggers per host.
- Opaque routing handles: host id, device ids, command ids and dedupe keys.
- Whether a frame is a command, prompt, webhook, response, event, stream or pairing frame, and whether it may be held.
- Public key thumbprints used to check device proofs.

## What the relay cannot see

- Prompts, code, diffs, terminal output, file names or repository names.
- Approval decisions, comments or credentials.
- Notification text: wake triggers carry only an opaque wake code.

## How long it keeps things

- Encrypted frames held for an offline host are kept for at most 24 hours, then deleted and reported as expired.
- Delivered frames are deleted as soon as the host acknowledges them; small receipts remain for up to 24 hours so retries are not delivered twice.
- Expiry and refusal receipts are deleted 24 hours after your device acknowledges them, and after 7 days at most.

## Limits of this guarantee

- The relay can delay, drop or reorder traffic; your devices detect tampering but cannot prevent an outage.
- Metadata above is visible to the relay operator (you, if self-hosted) and to Cloudflare as the hosting provider.
- Anything already shown on a device stays on that device after it is revoked.

## How this is enforced

- The relay source has no decryption code paths; a static gate (`pnpm --filter @tamma/relay opacity:check`) fails CI on decrypt-capable imports or APIs, payload decoding outside the routing header, or console logging.
- A log-scrub test plants canary strings in ciphertext and asserts they never appear in logs, control messages, diagnostics, wake payloads or stored metadata.
- Wake trigger payloads are exactly `{ "wakeCode": "<opaque>" }`.
