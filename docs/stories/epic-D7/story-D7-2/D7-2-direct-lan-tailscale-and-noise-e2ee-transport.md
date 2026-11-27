# Story D7-2: Direct LAN, Tailscale & Noise E2EE Transport

Status: drafted

## User Story

As a **paired mobile user moving around my house, my tailnet, and the wider
internet**,
I want **the companion to auto-discover and connect to `tammad` over direct
LAN (mDNS) or Tailscale when available, carry all traffic in Noise IK +
XChaCha20-Poly1305 authenticated E2EE frames regardless of path, switch routes
transparently (LAN↔Tailscale↔Relay) without losing my place, and resume exactly
from its sequence cursor after sleep or network change**,
So that **I get sub-10 ms local control with zero cloud hops when I'm home, the
same encrypted wire everywhere, no session restart or lost updates when the
network shifts under me, and reconnects inside the product's 2 s (LAN) / 4 s
(relay) budgets — with the transport's state always honestly visible.**

## Priority

P0 — the transport everything remote rides. D7-4's app, D7-5's queue, D7-6's
PTY stream, and D7-3's relay client all speak this wire; without it the
companion is a mock.

## Scope

**In scope:**

- **mDNS/LAN discovery + listener**: the daemon advertises `_tammad._tcp` on
  the local network (with a local-only bind posture); the phone discovers,
  pins the host fingerprint from pairing, and connects.
- **Tailscale discovery + transport**: detecting an available tailnet +
  the daemon's Tailscale address (from the pairing endpoint hints + local
  API status), connecting over it as a first-class path.
- **Noise IK handshake** (the shared constants from D7-1) for device
  sessions: identity fixation (host static key, device static key), replay
  protection, and the session key schedule.
- **E2EE framing**: length-prefixed XChaCha20-Poly1305 frames with nonces
  from the session schedule, sequence numbers, and the 1 MiB frame ceiling;
  CBOR payloads for binary-friendly data (PTY/diff chunks), JSON for
  commands.
- **Transparent route switching**: a connection manager that ranks paths
  (LAN > Tailscale > Relay), probes health, migrates the session between
  paths (with the seq-cursor as the continuity anchor), and announces
  switches ("switched to relay — LAN lost") per the UX contract.
- **Sequence-cursor resume**: subscribe-from-`after_seq` on reconnect; gap
  handling (> 128 events → compact projected snapshot + cursor) per
  SYSTEM-DESIGN §5; sleep/wake and network-change recovery inside the
  budgets.
- The shared **client-runtime connection manager** (`packages/client-
  runtime`) both the RN app and (later) any other remote client consume.

**Out of scope:**

- The Cloudflare relay itself + its offline holding (D7-3 — this story
  defines the relay *client* interface + route rank, and consumes D7-3's
  endpoint contract).
- Pairing/approval (D7-1 — this story consumes `SessionKeyMaterial`).
- The app's surfaces (D7-4) and push (D7-5).
- Multi-daemon/multi-host connections (v1: one host at a time).

## Acceptance Criteria

1. **LAN discovery & connection.** The daemon advertises via mDNS; a paired
   phone on the same LAN discovers and connects within 1 s (p95) without
   manual entry; the host fingerprint is verified against the pairing pin on
   every connection (a mismatched advertiser is rejected loudly, never
   silently connected).
2. **Tailscale path.** With a tailnet present (endpoint hint or local API
   detection), the phone connects over Tailscale as a ranked path; absence
   of Tailscale degrades gracefully (path simply not offered — no errors,
   no dead UI).
3. **Noise IK session security.** Every session runs the IK handshake with
   the paired static keys; a session with an unpaired/mismatched key fails
   with a typed error; handshakes are replay-proof (nonce/nonce-cache
   semantics pinned by tests).
4. **E2EE framing.** All post-handshake frames are XChaCha20-Poly1305
   authenticated with session-derived nonces and monotonic per-session
   sequence numbers; out-of-order/duplicate/garbled frames fail closed
   (typed error, connection torn down — never skipped); the 1 MiB frame
   ceiling is enforced on both ends.
5. **Transport transparency.** The RPC/event API surface above the
   connection manager is path-agnostic: commands, subscriptions, PTY
   streams, and diff chunks behave identically over LAN, Tailscale, and
   relay (verified by the same suite run against all three loopback fakes).
6. **Route ranking & switching.** The manager ranks LAN > Tailscale > Relay,
   health-probes (heartbeat cadence + latency), and migrates the session on
   path loss or degradation: the migration re-handshakes on the new path,
   resubscribes from the last received seq, and delivers a
   `TRANSPORT.SWITCHED` event + user-visible toast; the user loses no
   events (gap check pinned by test).
7. **Cursor resume after sleep/wake.** After app sleep/backgrounding and
   network changes, reconnect re-subscribes from `after_seq`; gaps ≤ 128
   events are replayed from the daemon's live window; larger gaps trigger
   the compact-snapshot path (bounded payload) and the UI reconciles —
   reconnects land within 2 s (LAN/Tailscale) / 4 s (relay) p95.
8. **Idempotent commands over the wire.** Every mutating command carries
   `command_id`; replays over a migrated connection return the original
   receipt (the D2 `command_receipts` surface) — tested by a
   migrate-mid-command scenario.
9. **Honest connection states.** The `ConnectionStatusDot` contract renders
   the full state set (LAN/Tailscale/relay/reconnecting/offline/revoked)
   with last-synced timestamps; reconnect backoff is visible, not mystical.
10. **Zero-knowledge on-path posture.** With a packet capture harness, plain
    LAN traffic shows only Noise handshakes + ciphertext frames (no
    plaintext commands, diffs, or identifiers beyond framing metadata);
    the same assertion runs against the relay loopback (D7-3 shares this
    suite).
11. **Perf budgets.** Event→phone render ≤ 150 ms p95 on LAN (the 50 ms
    daemon budget + transport); PTY/diff chunk streaming sustains 60 fps
    scroll on the phone with the frame ceiling respected; no unbounded
    buffers (ring-buffer scrollback caps honored end-to-end).

## Dependencies

- **D7-1** — pairing + `SessionKeyMaterial` + shared Noise IK constants
  (lockstepped in both plans).
- **D2** — `tammad` transport supervisor + socket lifecycle, seq-cursor
  replay/snapshot service, `command_receipts`, the 128-event live window.
- **tamma-crypto** — Noise IK + XChaCha20-Poly1305 (this story is the
  primary consumer for the transport key schedule).
- **D7-3** — the relay client interface (endpoint contract, hold/wake
  behavior); this story's route rank integrates it.
- **D7-4** — consumes the connection manager + `ConnectionStatusDot` RN
  twin.
- **Design corpus** — MOBILE-COMPANION-UX §8 (connection states table —
  authoritative), DESIGN-SYSTEM §4.21, DESIGN-STORIES J-09/J-10.

## Estimated Effort

6–8 days

## Dev Notes

- **One wire, three paths** is the architectural point: the RPC/event layer
  never knows the path; only the connection manager does. Resist any
  "LAN-fast-path" shortcut that forks the protocol — the frame layer is the
  product's security boundary and must be identical everywhere.
- mDNS advertisement carries the *instance name* + port only — the
  fingerprint pin lives in the phone's SecureStore from pairing; discovery
  data is never trusted for identity (AC1's mismatch rule).
- Tailscale detection: read the pairing hint first (daemon-side truth),
  local API (`tailscale status`) as a secondary signal; absence is a
  non-state, never an error.
- The 128-event gap threshold and compact-snapshot behavior come from
  SYSTEM-DESIGN §5 — do not fork a mobile-specific policy.
- Reconnect backoff: exponential with jitter, capped at 30 s, visible in
  the status dot's detail; user-initiated "sync now" always overrides.
- Heartbeat cadence 2 s on active paths; the phone drops to a slow probe
  (30 s) in background per OS constraints, and the wake path is the cursor
  resume (not a poll storm).
- The connection manager lives in `packages/client-runtime` so the desktop
  (potential future remote-client reuse) and RN share it — keep it RN-safe
  (no Node APIs).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
