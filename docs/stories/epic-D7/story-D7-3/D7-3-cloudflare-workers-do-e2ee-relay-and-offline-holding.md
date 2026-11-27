# Story D7-3: Cloudflare Workers/DO E2EE Relay & Offline Holding

Status: drafted

## User Story

As a **mobile user away from home (no LAN, no tailnet) — and as a host that
sometimes goes offline entirely**,
I want **a Cloudflare Workers + per-host Durable Objects relay that forwards
only opaque, bounded, E2EE frames between my phone and my daemon (WebSocket
Hibernation for cost-efficient always-on presence), and that honestly *holds*
my offline prompts and webhook triggers (24 h TTL, deduplicated) until one side
reconnects**,
So that **I keep full remote control through NATs and IP churn while the relay
remains mathematically unable to read my prompts, diffs, code, or credentials
(packet-inspection-proven), my commands never double-execute across retries,
and nothing I sent while the host was down is silently dropped or silently
delivered — the holding queue tells both sides the truth.**

## Priority

P0 — the away-from-desk half of the remote promise (PRODUCT-SPEC §3.4;
ADR-D5). Without the relay, the companion works only at home/on-tailnet, and
the "on-the-go reviewer" persona (PRODUCT-SPEC §2) has no product.

## Scope

**In scope:**

- **`apps/relay`** (Cloudflare Workers + Durable Objects): one DO per host
  (`hostId`), SQLite-backed per-DO state (presence, device sessions, held
  frames), the **WebSocket Hibernation API** for idle sockets, and the
  ingress router (Worker) that fans devices/hosts into their DO.
- **Opaque frame forwarding**: relay accepts only bounded (≤ 1 MiB),
  versioned, ciphertext frames + routing metadata (hostId, deviceId); no
  parse, no store-plaintext, no logging of content; rate limits + abuse
  bounds (per-device queues, frame size, connection caps).
- **Offline holding**: when the host is disconnected, device→host frames
  that are *holdable* (commands/prompts/webhook triggers) persist in the
  DO's SQLite with **24 h TTL** and **delivery dedup** (command_id /
  dedupe key); held frames deliver in order on host reconnect; expiry is
  explicit on both ends (honest `failed: expired` to the phone).
- **Wake triggers**: the relay's content-free push trigger path — when a
  held frame arrives (or a device connects), the relay signals the host's
  push channel (via the daemon-registered APNs/FCM trigger sender; payloads
  carry no content beyond an opaque wake code) — the mechanism D7-5's
  notifications ride.
- **Relay pairing continuation**: the QR's relay URL hint contract (D7-1)
  + the pairing transcript's relay path.
- **Ops**: deployment (wrangler), per-DO observability (counters only:
  frame counts, byte counts, queue depths — no content), abuse budget,
  the privacy statement surface.

**Out of scope:**

- The client transports/route manager (D7-2 — this story implements the
  relay *endpoint* its client talks to).
- The push notification *rendering* and Live Activities (D7-5).
- Any decryption, content inspection, or per-user analytics (by design —
  and asserted against).
- Multi-region routing (single region v1; DO locality is the host's
  pinned region).

## Acceptance Criteria

1. **Per-host DO isolation.** Each host gets exactly one DO (`hostId` =
  the daemon's stable id); a device's frames never touch another host's DO
  (cross-tenant test: two hosts, one device each, byte-level isolation
  assertion).
2. **Opaque forwarding only.** The relay's code paths have no decrypt
  capability; frames are forwarded (or held) as opaque bytes with routing
  metadata; a static analysis gate (forbidden-API scan: no crypto-decrypt
  imports, no body-field access beyond routing) + the shared packet-capture
  suite (D7-2 AC10) prove it in CI.
3. **Bounded frames.** Frames > 1 MiB are refused with a typed error;
  per-device and per-DO rate limits (frames/s, bytes/s, queue depth) apply
  and exceed with typed, honest errors — no silent drops.
4. **WebSocket Hibernation.** Idle WebSocket pairs hibernate (state
  serialized into the DO, sockets released); wake-on-incoming-frame
  restores the pair; the hibernation path is verified by a scripted
  idle-then-deliver test (no lost frames across hibernate/wake) and keeps
  the DO billable-window profile flat (the Saqr cost posture).
5. **Holding semantics.** With the host offline, holdable frames (commands
  with `command_id`, prompts, webhook triggers) persist in the DO's SQLite
  with a 24 h TTL and a dedupe key; duplicates (same command_id retried by
  the phone) are collapsed — the host receives each exactly once; delivery
  order is preserved per device.
6. **Honest hold states.** The phone can query its held frames' states
  (`held / delivered / expired / refused`); expiry at 24 h produces an
  explicit `expired` receipt the phone renders as `failed: expired —
  not delivered` (the J-10 taxonomy); the host learns about expired-held
  frames on reconnect (audit list, not silent garbage).
7. **Host reconnect delivery.** On host reconnect, held frames deliver in
  order, delivery is acknowledged to the DO, and the daemon's
  `command_receipts` idempotency makes any retry (e.g. the phone
  reconnects and re-sends after a delivery acknowledgment was lost)
  at-most-once — the end-to-end dedup test drives the ambiguous-loss
  scenario.
8. **Content-free wake triggers.** When a holdable frame arrives while the
  host is offline, the relay requests a push wake (via the daemon's
  registered trigger channel) whose payload is content-free (opaque wake
  code only); packet inspection of APNs/FCM payloads asserts no content
  (shared with D7-5's suite).
9. **Relay pairing path.** The QR's relay hint works end-to-end: pairing
  transcript over the relay (D7-1's flow), host approval delivered through
  the DO, session established — tested against the production-shaped
  worker (miniflare).
10. **Abuse & correctness bounds.** Unauthenticated/DPoP-invalid requests
    are refused at the ingress; a device not in the host's registry cannot
    attach (typed refusal); queue depth caps (e.g. 1k held frames/host)
    refuse honestly; the DO's SQLite stays bounded (TTL sweep + delivered
    pruning) — a soak test pins memory/storage after a simulated abusive
    day.
11. **Observability without content.** Counters only (frames, bytes, queue
    depth, wake count per host) surfaced to the daemon's diagnostics; no
    content logs (the log-scrub test plants marker strings in frames and
    asserts their absence in worker logs/DO state dumps beyond ciphertext).
12. **Deployment & privacy.** Wrangler deploy pipeline (CI), the privacy
    statement ("what the relay can see: timing, sizes, counts") rendered
    in mobile Settings (MOBILE §3.5) from a versioned doc — the UI never
    overstates the guarantee.

## Dependencies

- **D7-1** — pairing hint contract + device registry semantics (the relay
  consults the DO's mirrored device allowlist, sourced from host-confirmed
  registry updates).
- **D7-2** — the frame format, transport client interface, and the shared
  packet-capture suite; the loopback fake this story replaces.
- **D2** — the daemon's relay client (reconnect, held-frame ingestion,
  `command_receipts`), push trigger sender registration.
- **D7-5** — consumes the wake-trigger path for real notifications.
- **External** — Cloudflare account, Workers + DO entitlements, wrangler
  toolchain; miniflare for CI.
- **Design corpus** — MOBILE-COMPANION-UX §8 (transport states) + §7
  (content-free push principle), DESIGN-STORIES J-10; Saqr's DO SQLite +
  WebSocket Hibernation + XChaCha20 posture and T3 Connect's offline
  holding/dedup as the named inspirations (design references).

## Estimated Effort

7–9 days

## Dev Notes

- **The DO is the host's mailbox, not a broker**: routing state is
  host-scoped, held frames are per-device FIFOs with dedupe maps, and the
  ingress Worker is a thin fan-in/fan-out. Keep the Worker stateless; all
  state in the DO's SQLite (saqr pattern).
- **Hibernation correctness > hibernation cleverness**: the hibernate/wake
  path must be as boring as connect/disconnect — the scripted
  idle-then-deliver test is the acceptance, and any lost-frame bug there
  is a release blocker.
- Dedup lives in two places by design: the DO collapses retries (keyed by
  command_id) and the daemon's `command_receipts` makes execution
  at-most-once. The ambiguous-loss test (AC7) exists because exactly-once
  delivery is a lie; at-most-once execution + honest receipts is the truth
  this product tells.
- TTL sweep is a DO timer task (and on-access lazy sweep); expiry receipts
  persist until the phone acks them (bounded, pruned after ack + 24 h).
- The forbidden-API static gate is deliberately blunt (no `crypto.
  decrypt`-shaped imports, no access to frame bodies outside the forwarding
  function) — reviewed with the same posture as the motion lint (allow-list
  with justification).
- Wake-trigger payloads: `{wakeCode}` only, per the content-free principle
  (MOBILE §7); the daemon maps wakeCode → its own E2EE channel sync. The
  relay never constructs notification content.
- Cost posture: hibernation + bounded queues keep the free-tier profile
  realistic for one host + a few devices; the soak test's counters double
  as the cost estimate input.

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
