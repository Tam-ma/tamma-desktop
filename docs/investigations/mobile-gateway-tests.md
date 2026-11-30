# Mobile gateway: adversarial test plan

Companion to `docs/investigations/mobile-gateway.md`. That document explains how the gateway is
built; this one maps the **attack surface** of the phone ↔ `tammad` path (LAN WebSocket and the
Cloudflare relay leg) to the code that enforces each property, and to the tests in
`crates/tammad/tests/mobile_gateway_adversarial.rs` that try to break it. Line numbers refer to
`feat/mobile-companion-live` at the time of writing.

## Threat model

| Attacker | Has | Wants |
|---|---|---|
| LAN peer | reachability to `ws://<host>:<port>/saqr` | crash the daemon, mint a session, exhaust pairing, read another phone's replies, flip settings |
| Malicious paired phone | its own keys, a live session | call local-only methods (approve/revoke/config/backup), inject sender/mode overrides, replay proofs, re-execute receipts |
| Relay (or a peer behind it) | the host id, the ability to deliver arbitrary binary/text frames to the host | spoof routing, evict sessions, make the host ack held frames it never executed, keep the host reconnecting |
| Offline holder of a sealed envelope | a copy of a held frame | execute it after revocation, re-execute it, use it for non-holdable methods |

Trust boundaries: the relay authenticates devices (`packages/saqr-relay/src/host-do.ts:451` refuses
an envelope whose `deviceId` differs from the socket's identity), so the host treats the routing
header as relay-attested but never as authenticated by itself — every live op still has to pass
Noise + DPoP on the host.

## Attack surface, by layer

### 1. Listener and socket (`crates/tammad/src/ipc/gateway/mod.rs`)

| Property | Where | Test |
|---|---|---|
| Only `POST /saqr` with no `Origin` upgrades (CSWSH defence) | `serve::check` 218–226 | `handshake_path_and_origin_are_enforced` |
| Handshake must finish in 10 s | 227–231 | not covered (needs a 10 s stall) |
| Message **and** frame capped at 1 MiB (inclusive) | `limits` 211–215; `LIMIT` 29 | `oversize_messages_are_rejected_and_the_listener_survives` |
| At most 64 concurrent sockets; the 65th is dropped at accept | 206 | `connection_cap_refuses_the_65th_socket_until_slots_free` |
| Idle socket closed after 120 s | 246 | not covered |
| Text/Close frames end the connection; Ping/Pong ignored | 258–259 | `garbage_frames_before_authentication_are_refused_without_state_change` |
| Every binary packet answered with the same op or `FF ‖ code`; oversized *replies* close the session instead of truncating | `packet` 288–309 | reply side not covered (needs a > 1 MiB host result) |
| Empty packet → op 0 → `FRAME.MALFORMED` (no panic on `split_first`) | 289 | `garbage_frames_…` |
| Op 1 is the only unauthenticated success (signed bundle) | 318–324 | `garbage_frames_…` |
| Op 2/3 bodies > 65 535 bytes are `FRAME.MALFORMED` before touching the rate limiter | 325 | `garbage_frames_…` |
| Op 3 over relay must match the envelope's `deviceId`; a new session on a socket closes the previous one | 332–341 | `relay_routes_devices_but_refuses_identity_substitution`, `two_phones_are_isolated_on_lan` |
| Op 4 without a session → `SESSION.UNKNOWN` | 345–348 | `garbage_frames_…` |
| Subscription cursor follows `subscribed`; `drop` closes the session | 359–368, 270–276 | `event_subscription_resumes_from_after_seq` |
| Push loop (350 ms) closes the socket when the session disappears | 239–245 | `revocation_closes_live_sessions_and_stops_pushes` |

Settings (`settings` 93–118, `supervise` 120–159): `remote.config.set` is parsed with
`deny_unknown_fields` (32–68), relay URLs must be TLS or loopback origins (`relay::endpoint`
7–26), a change tears down and rebuilds the listeners, the LAN loop retries every second.
Repository-scoped config does not reach the gateway because `read_config` resolves the `remote`
section without a repo (81–91). Tests: `lan_settings_apply_live`, `remote_config_validation_…`,
`lan_port_in_use_retries_until_free`, `lan_enabled_survives_restart`.

### 2. Relay host connection (`crates/tammad/src/ipc/gateway/relay.rs`)

| Property | Where | Test |
|---|---|---|
| Host presents a DPoP proof (GET, connect URL) and its allowlist generation | 45–53 | `relay_connects_with_proof_and_ignores_garbage` |
| Hello must be `v1 / role host / generation` or the connection is dropped | 59–66 | `relay_reconnects_after_bad_control_frames` |
| Binary frames must decode as envelopes addressed to this host | `route` 196–200 | `relay_connects_with_proof_and_ignores_garbage` |
| Pairing frames may only carry op 1/2; command frames only op 3/4; others dropped | 226–233 | `relay_connects_with_proof_and_ignores_garbage` |
| Op 3 identity substitution is refused and the half-opened session is closed | `mod.rs` 332–337 | `relay_routes_devices_but_refuses_identity_substitution` |
| Held frames: inner and outer routing must agree; non-holdable methods are refused; nothing is acked for an unknown/revoked device | 202–219, `service.rs` 1621–1729 | `relay_held_envelopes_require_matching_routing` |
| Non-JSON text or `ALLOWLIST_STALE` drops the connection (fail closed) | 178–183 | `relay_reconnects_after_bad_control_frames` |
| Oversize relay frame hits the same 1 MiB socket cap → reconnect with backoff | 54–58, 27–41 | `relay_reconnects_after_bad_control_frames` |
| Allowlist re-synced on every (re)connect, generation change triggers a re-send | 96–104 | `relay_connects_with_proof_and_ignores_garbage` |

### 3. Pairing (`crates/tamma-saqr/src/service.rs`)

| Property | Where | Test |
|---|---|---|
| Global provisional budget: 30 op-2 per minute, counted **before** parsing | 759–777, 782 | `pairing_rate_limit_is_global_and_recovers` |
| Per-invitation attempts (5), consumed, expired, unknown — attempts count even on failure | 816–862 | `invitation_is_single_use_and_pins_are_enforced` |
| Invitation expiry is enforced on the host clock, not the QR | 842–847, 1025–1032 | `expired_invitation_is_refused` |
| Noise static must equal the claimed fingerprint; DPoP key must equal the claimed JWK; proof bound to the SAS transcript (`ath`) and `pair` htu | 865–894 | `invitation_is_single_use_and_pins_are_enforced` |
| DPoP `jti` replay refused | 895–897 | `dpop_and_command_replays_are_refused` |
| Already-active device cannot pair again | 855–860 | `invitation_is_single_use_and_pins_are_enforced` |
| Session before approval → `PAIRING.PENDING` / `PAIRING.REJECTED` / `DEVICE.UNKNOWN` | 1241–1263 | `session_before_approval_is_pending_then_rejected` |
| Approval with wrong SAS is terminal, closes the request, leaves the invitation for a full re-run | 1033–1049 | `session_before_approval_is_pending_then_rejected` |
| Approval consumes the invitation atomically and supersedes sibling requests | 1050–1084 | `second_pairing_on_one_invitation_is_superseded` |
| Revoked device may re-pair with a new generation | 1060–1068 | `revocation_closes_live_sessions_and_stops_pushes` |

### 4. Live commands (`service.rs` `frame` 1364–1475, `commit` 1528–1618)

| Property | Where | Test |
|---|---|---|
| Truncated / zero-length / garbled records tear the session down (`NOISE.*`, `FRAME.MALFORMED`) | 1376–1394, `record.rs` 119–134 | `truncated_and_garbled_records_tear_the_session_down` |
| Record flag validated only after authentication; unknown flag → malformed | `record.rs` 85–94 | `truncated_and_garbled_records_…` |
| Reassembly ≤ 1 MiB across several op-4 packets; stall > 30 s → `FRAME.REASSEMBLY_TIMEOUT` | `record.rs` 77–98 | `reassembled_frames_beyond_one_mib_are_rejected`, `stalled_reassembly_times_out` |
| Non-JSON / non-object frames are refused without executing | 1398–1412 | `truncated_and_garbled_records_…` |
| Allowlist: everything not listed → `REMOTE.METHOD_FORBIDDEN`; terminal-shaped names → `REMOTE.PTY_FORBIDDEN` (case-insensitive, prefix/`.pty.`/suffix) | 1413, `allowlist.rs` 41–71 | `remote_allowlist_refuses_every_local_or_terminal_method` |
| Sender / mode overrides refused for thread methods | `ipc/saqr.rs` 172–174 | `remote_allowlist_…` |
| DPoP pinned to the session: approved JKT, `rpc` htu, POST, 60 s age, 5 s skew, `nonce` = binding nonce, `ath` = handshake hash, `jti` replay | 1414–1428, `dpop.rs` 212–278 | `dpop_and_command_replays_are_refused` |
| Generation fence and admission re-checked under the writer lock; revocation-class errors close the session | 1530–1542, 1444–1458 | `revocation_closes_live_sessions_and_stops_pushes` |
| Same `commandId` replays the stored receipt with `duplicate:true`, no second execution; receipts are per device | 1567–1578, 1609–1612 | `dpop_and_command_replays_are_refused`, `two_phones_are_isolated_on_lan` |

### 5. Revocation and events

| Property | Where | Test |
|---|---|---|
| Revoke: status + generation bump, envelope keys shredded, pending requests closed, live sessions removed, DPoP cache forgotten | 1735–1790 | `revocation_closes_live_sessions_and_stops_pushes` |
| New session for a revoked device → `DEVICE.REVOKED` | 2013–2025 | same |
| `events.resume`: unknown store, cursor ahead or gap > 128 → `snapshot:true`; otherwise only `seq > after_seq` | `ipc/saqr.rs` 126–150 | `event_subscription_resumes_from_after_seq` |
| Pushes (`op 05`) are incremental pages sealed on the same session; unsubscribe cancels | 1478–1525, `mod.rs` 278–287 | same |

## Observations (not bugs, worth knowing)

- `relay.rs:221` removes a device's channel from the peer map **before** validating the
  frame/op. An invalid op sent as device D evicts D's own live session (`route` 226–233 then
  drops the channel, whose `Drop` closes the session). Only the relay could spoof `D`, and it
  refuses to (`host-do.ts:451`), so this is a self-inflicted fail-closed path.
  `relay_connects_with_proof_and_ignores_garbage` pins it.
- `relay.rs:168` drops `route()` errors silently: a held frame for an unknown, revoked or
  non-holdable method gets no ack, so the relay will keep redelivering it until its TTL.
- Read-only methods (`device.list`, `command.status`, `remote.ping`, lists, `diff.read`,
  `events.resume`, `quota.read`) are not receipted (`service.rs` 1543–1566, 1595–1608): a
  replayed `commandId` re-executes with `duplicate:false`. Harmless for reads, but it means the
  "same commandId replays the receipt" sentence in the spec only holds for mutations.
- `mod.rs:206`: the 64-socket cap is first-come-first-served and unauthenticated; 64 idle sockets
  hold every slot for the 120 s idle window.
- `mod.rs:127`: a `remote` section that fails to parse (set through `config.set_local` directly)
  silently becomes "everything disabled" rather than surfacing an error.
- `mod.rs:258`: Ping/Pong frames are consumed without a flush, so the automatic Pong leaves with
  the next reply rather than immediately.
- `service.rs:326`: `clean_label` strips Cc controls only; bidi overrides and zero-width
  characters survive into the desktop approval prompt.
- `ipc/saqr.rs:176–197`: `thread.read` returns the whole thread without a size cap on the remote
  side; a thread whose messages/outputs exceed 1 MiB would answer `FRAME.TOO_LARGE` and close
  the session every time (the reply path in `mod.rs` 299–306). Not reproduced here (needs a
  > 1 MiB thread); flagged for the companion spec.

## Results

`cargo test -p tammad --test mobile_gateway_adversarial` — 20 tests, all passing, none ignored.
Run time ≈ 3 s in parallel; every wait is a condition (`remote.status` route, socket close,
reply) except one deliberate negative check (600 ms with no push after unsubscribe).

LAN suite:

| Test | Covers |
|---|---|
| `garbage_frames_before_authentication_are_refused_without_state_change` | unknown ops, empty packet, oversized handshake bodies, op 4 without session, text/close frames, no state change |
| `handshake_path_and_origin_are_enforced` | wrong path and `Origin` header → HTTP 403 |
| `oversize_messages_are_rejected_and_the_listener_survives` | exactly 1 MiB accepted, 1 MiB + 1 and fragmented oversize rejected, listener intact |
| `connection_cap_refuses_the_65th_socket_until_slots_free` | 64-socket cap and recovery |
| `truncated_and_garbled_records_tear_the_session_down` | truncated, zero-length, garbled, bit-flipped, bad-flag, non-JSON records; non-fatal validation errors keep the session |
| `reassembled_frames_beyond_one_mib_are_rejected` | multi-packet reassembly past 1 MiB → `FRAME.TOO_LARGE`, session closed |
| `stalled_reassembly_times_out` | `FRAME.REASSEMBLY_TIMEOUT` via the injected host clock |
| `remote_allowlist_refuses_every_local_or_terminal_method` | 44 forbidden names, 11 terminal shapes, sender/mode overrides, nothing changed |
| `expired_invitation_is_refused` | handshake and approval after expiry (host clock) |
| `invitation_is_single_use_and_pins_are_enforced` | unknown code, Noise fingerprint claim, JWK claim, DPoP replay on op 02, consumed code, already paired, client-side pin |
| `second_pairing_on_one_invitation_is_superseded` | sibling requests superseded, per-code attempt budget |
| `session_before_approval_is_pending_then_rejected` | `DEVICE.UNKNOWN` / `PAIRING.PENDING` / `PAIRING.REJECTED`, SAS mismatch re-run, key substitution, htu binding, op 03 replay, one session per socket |
| `pairing_rate_limit_is_global_and_recovers` | 30/min budget consumed by garbage, blocks a legit phone, window slides |
| `dpop_and_command_replays_are_refused` | proof replay, stale/future iat, htm/htu/nonce/ath/jti/key bindings, receipt replay `duplicate:true`, reads not receipted, pipelining, per-device receipts |
| `revocation_closes_live_sessions_and_stops_pushes` | subscribed socket closed, plain socket `SESSION.UNKNOWN`, new handshake `DEVICE.REVOKED`, other phone unaffected, re-pair generation |
| `lan_settings_apply_live` | defaults, port 0, disable closes sockets and refuses connections, new port, restart persistence |
| `remote_config_validation_rejects_malformed_documents` | 14 malformed documents, nothing applied |
| `lan_port_in_use_retries_until_free` | listener retry loop |
| `event_subscription_resumes_from_after_seq` | push pages, ordering, polling cancels, cursor ahead / unknown store / gap > 128 → snapshot, unsubscribe stops pushes |
| `two_phones_are_isolated_on_lan` | concurrent replies, cross-decryption fails, per-device receipts, cross-socket replay fails closed, one session per socket |

No bugs found in the LAN path. One behaviour worth spelling out for client authors: a record
that is sent on the wrong socket (or lost) burns a Noise send nonce, so the legitimate session's
next record also fails server-side decryption (`NOISE.DECRYPT_FAILED`) and the session is torn
down — by design; clients must reconnect rather than resend on ambiguity.

Relay suite (a fake Cloudflare relay in front of the host connection: it upgrades
`/v1/hosts/<jkt>/connect?role=host`, verifies the host DPoP proof and allowlist-generation
header, sends `hello`, consumes `allowlist.sync` + `hold.sync`):

| Test | Covers |
|---|---|
| `relay_connects_with_proof_and_ignores_garbage` | non-envelope bytes, envelope v2, bad header, other host id, wrong frame-type/op pairs → all dropped; two live device sessions through the relay, replies routed and sealed per device; an invalid op evicts only its own channel; `allowlist.sync` re-sent on a new approval; clean close → reconnect with fresh proof and both syncs |
| `relay_routes_devices_but_refuses_identity_substitution` | E's header carrying D's handshake → `FRAME.MALFORMED`, half-opened session closed, no session leaks; D's records under E's header → `SESSION.UNKNOWN` for E, D intact |
| `relay_held_envelopes_require_matching_routing` | command-id / device-id / dedupe-key mismatches, unknown device, `remote.ping` offline (`REMOTE.LIVE_REQUIRED`), holdable `event` frame → dropped without ack; the matching delivery is acked and sealed; redelivery is `duplicate:true`; a revoked device's held frame gets no ack and the connection stays up |
| `relay_reconnects_after_bad_control_frames` | non-JSON text and an oversize frame → hang up and reconnect; healthy after |
| `relay_reconnects_after_stale_allowlist_or_bad_hello` | `ALLOWLIST_STALE` → hang up; hello without a generation refused before any sync; valid hello recovers |

Total: 25 tests, all passing, none ignored, ≈ 5 s per run in parallel, deterministic across
three consecutive runs. Waits are conditions (route published/withdrawn, socket closed, reply,
push, re-sync); the only negative waits are the 600 ms "no push after unsubscribe" and the
bounded reads around relay reconnects (host back-off 1–2 s).

## Bugs found

None. Every adversarial input was refused with a stable code or a closed socket and no daemon
state changed. The observations above are design trade-offs worth revisiting, not defects.
