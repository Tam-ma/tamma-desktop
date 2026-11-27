# Implementation Plan — Story D7-2: Direct LAN, Tailscale & Noise E2EE Transport

## Scope & Deliverable

When this story is done, paired devices hold encrypted sessions with `tammad`
over any available path: the daemon advertises **mDNS LAN** presence and
accepts **Tailscale** connections; sessions run the **Noise IK handshake**
(D7-1's constants) and every frame is **XChaCha20-Poly1305**-authenticated with
session nonces + monotonic sequence numbers and the 1 MiB ceiling. The shared
**connection manager** (`packages/client-runtime`) ranks LAN > Tailscale >
Relay, health-probes, **migrates sessions transparently** between paths, and
**resumes from the sequence cursor** after sleep/network change (gap ≤ 128 →
live replay; larger → compact snapshot) inside the 2 s / 4 s reconnect budgets.
The `ConnectionStatusDot` RN twin renders the honest state set. The relay
*client* interface is defined here and implemented against D7-3's endpoint
(loopback fake until it lands).

## Pre-Reading

- `docs/stories/epic-D7/story-D7-2/D7-2-direct-lan-tailscale-and-noise-e2ee-transport.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §8 (connection states —
  authoritative), §1 (budgets)
- `docs/architecture/SYSTEM-DESIGN.md` §1 (E2EE Remote Gateway), §5 (frames,
  cursors, 128-event window, idempotency), §2 ADR-D5, §6.3
- `docs/spec/PRODUCT-SPEC.md` §3.4, §5 (reconnect budgets, relay guarantee)
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.21 `ConnectionStatusDot`
- Sibling plans: D7-1 (pairing + `SessionKeyMaterial` + Noise constants),
  D7-3 (relay endpoint + holds — the client interface defined here is its
  consumer contract), D7-4 (app consumption), D7-5 (push wake-ups ride this
  transport's sync), D2 (transport supervisor, replay/snapshot service,
  receipts), tamma-crypto crate plan

## Design Decisions

- **D1 — Frame layer is the security boundary, one implementation.**
  `FrameCodec`: length-prefix + XChaCha20-Poly1305 + per-session 64-bit
  counter nonce + body (CBOR | JSON per frame header). Rust side
  (`tamma-remote/src/frame.rs`) and TS side (`client-runtime/src/frame.ts`)
  share test vectors generated from `tamma-crypto` fixtures — cross-language
  conformance is a CI gate, not an aspiration.
- **D2 — The RPC/event API is path-agnostic.** `Connection` exposes
  `call(method, params, {commandId?})`, `subscribe(fromSeq, filter)`,
  `openStream(channel)` (PTY/diff) — identical over every transport
  implementation (`LanTransport`, `TailscaleTransport`, `RelayTransport`).
  The suite runs the same scenarios against all three loopback fakes (AC5).
- **D3 — Route manager is a state machine, not an if-tree.** States:
  `connected(path) / probing(path) / migrating(from,to) / offline /
  revoked`. Inputs: heartbeat results, OS network events, user "sync now".
  Migration = new-path handshake → resubscribe(lastSeq) → verify gap →
  emit `TRANSPORT.SWITCHED` → old path closed. The phone's UI subscribes to
  the state machine (the status dot), never to sockets.
- **D4 — Identity comes from pairing, discovery provides reachability
  only.** mDNS instance + port, Tailscale IP — all untrusted; every
  handshake pins the host static key (D7-1). A mismatched advertiser =
  typed `HOST_FINGERPRINT_MISMATCH`, surfaced loudly (AC1).
- **D5 — Gap policy is the daemon's (shared).** `subscribe(afterSeq)` →
  daemon answers `{liveReplay: frames[]}` when the gap ≤ 128, else
  `{snapshot: compactProjection, cursor}` — the exact SYSTEM-DESIGN §5
  behavior; the client reconciles by swapping state, not merging.
- **D6 — Relay client interface (consumed by D7-3).**
  `RelayTransport implements Transport` with `connect(deviceKeys, relayUrl,
  hostId)`; the relay sees only opaque frames + host/device routing ids.
  Until D7-3 lands, `LoopbackRelayTransport` (an in-process WebSocket fake
  with the same opacity rules) exercises the client — the conformance suite
  treats it as the relay stand-in (AC5/10).
- **D7 — RN-safe client-runtime.** No Node APIs; WebSocket + WebCrypto
  (XChaCha20 via a vetted pure-TS/libext implementation — or React Native
  QuickCrypto where available; decision recorded in the crate README with
  the test-vector gate as the correctness proof either way).
- **D8 — Heartbeats & background.** 2 s active heartbeat; background:
  OS-driven (apns/bg fetch wake → sync-from-cursor, D7-5 owns the wake
  triggers); backoff exponential+jitter capped 30 s; "sync now" overrides.

## Implementation Steps

1. **CREATE `crates/tamma-remote/src/frame.rs` + `noise.rs`** — the frame
   codec, Noise IK session (constants from `tamma-crypto`), nonce/counter
   management, 1 MiB enforcement; generate the cross-language test-vector
   fixture file (`packages/contracts/fixtures/frame-vectors.json`).
2. **CREATE `crates/tammad/src/remote/transport_supervisor.rs`** — LAN
   listener (mDNS advertise via `mdns-sd`-class crate; bind posture:
   local interfaces only), Tailscale path accept (same listener bound to
   the tailnet interface — discovery hints from D7-1's payload), session
   registry keyed by deviceId, per-session seq counters + replay window,
   socket lifecycle hooks for revocation (D7-1's `closeDevice`).
3. **CREATE `crates/tammad/src/remote/gap_service.rs` wiring** — bind
   `subscribe(afterSeq)` to the D2 replay/snapshot service (D5); ≤ 128 →
   live frames; else compact snapshot; both bounded.
4. **CREATE `packages/client-runtime/src/frame.ts` + `noise.ts`** — the TS
   twins; conformance against the generated vectors (both directions).
5. **CREATE `packages/client-runtime/src/connection.ts`** — the `Connection`
   API (D2) + `RouteManager` (D3): transports (LAN, Tailscale, relay —
   D6's interface + loopback fake), heartbeat/probe, migration state
   machine, backoff, "sync now"; emits transport state events for the UI.
6. **CREATE `packages/client-runtime/src/transport/lan.ts`,
   `tailscale.ts`, `relay.ts`** — transport implementations over RN-safe
   sockets/WebSocket; fingerprint pinning on every handshake (D4).
7. **CREATE the `ConnectionStatusDot` RN twin** (`packages/ui-shared`) +
   the transport-state → dot-state mapping table (MOBILE §8) with tests.
8. **CREATE the conformance + soak suites** (below) + wire the reconnect
   budgets into the mobile CI soak (device farm or headless RN harness).
9. **Integrate D7-1's dev harness** — the pairing flow's post-approval step
   now establishes a real LAN session (loopback) through this story's
   `Connection` (replacing D7-1's stub transport — lockstep MODIFY noted
   in both plans).

## Data & Schemas

- **No persistent schema changes.** Sessions/keys/counters are in-memory
  (daemon + phone); `command_receipts` (D2) provides idempotency; transport
  state events append to the stream.
- **Wire schemas:** frame header `{v, kind: 'json'|'cbor', seq, flags}` +
  encrypted body; `TransportStateEvent {state, path?, reason?, lastSeq?}`;
  test-vector fixture (generated, versioned).
- **Phone-local:** last-received seq + per-path health stats (ring buffer,
  diagnostics-only).

## Events

- **Emits (daemon):** `TRANSPORT.ESTABLISHED` `{path, deviceId}`,
  `TRANSPORT.SWITCHED` `{from, to, reason}` (migration completion),
  `TRANSPORT.LOST` `{path, reason}`, `DEVICE.SESSION.STARTED/ENDED`
  (D7-1's family, transport-tagged).
- **Consumed (client side):** daemon event stream from `after_seq` (the
  whole point); OS network events; D7-5's push wake triggers (later).
- **RPC surface:** `call`/`subscribe`/`openStream` as D2's router exposes
  (path-agnostic — AC5).

## TDD Test Plan

Rust tokio tests (daemon side), TS/Vitest (client-runtime), cross-language
conformance, and a mobile soak harness (headless RN + loopback daemon).

- **`frame_codec_tests` (Rust + TS twins)** — round-trip JSON+CBOR bodies;
  tampered ciphertext → typed failure, connection torn; duplicate seq →
  failure; > 1 MiB → refused; nonce counter monotonicity; cross-language
  vectors both directions (generated fixture). **AC4.**
- **`noise_session_tests`** — happy handshake (paired keys); unpaired key →
  typed `SESSION_KEY_MISMATCH`; replayed handshake → rejection; session
  key derivation matches D7-1's `SessionKeyMaterial` interface. **AC3.**
- **`lan_discovery_tests`** — advertise → discover → connect ≤ 1 s
  (loopback mDNS fake, measured); fingerprint-mismatch advertiser rejected
  loudly, no session. **AC1.**
- **`tailscale_path_tests`** — endpoint hint → ranked path; no tailnet →
  path absent, no error surface. **AC2.**
- **`route_migration_tests`** — LAN→relay migration mid-subscription: zero
  lost events (gap check over a scripted event feed), `TRANSPORT.SWITCHED`
  emitted, old path closed; migration while a command is in flight →
  receipt preserved (idempotent replay via `command_id`). **AC6/8.**
- **`cursor_resume_tests`** — sleep/wake simulation: gap ≤ 128 → replayed
  frames, no snapshot; gap > 128 → snapshot path with bounded payload;
  reconnect latency budgets: 2 s (LAN loopback) / 4 s (relay fake) p95.
  **AC7.**
- **`path_agnostic_suite.ts`** — the same scenario set (subscribe, command,
  PTY stream, diff chunks) green against LAN, Tailscale-fake, and relay-
  fake transports. **AC5.**
- **`packet_capture_tests`** — loopback capture (pcap fixture): no
  plaintext payloads/identifiers beyond framing metadata on LAN or relay
  fake; shared with D7-3 (AC10).
- **`connection_status.test.ts`** — state → dot mapping table complete
  (MOBILE §8's six states + last-synced timestamps); RN twin contract.
  **AC9.**
- **`mobile_soak.ts` (headless RN harness)** — 30-minute scripted session:
  background/foreground cycles, path flaps, event bursts; zero lost
  events (cursor ledger), no unbounded memory (scrollback caps), steady
  fps on chunk streams. **AC11 + budgets.**
- **`client_runtime.rn.test.ts`** — no Node API usage lint (D7 guard).

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 LAN discovery + fingerprint pin | 2, 6 | `lan_discovery_tests` |
| 2 Tailscale path | 2, 6 | `tailscale_path_tests` |
| 3 Noise IK sessions | 1, 4 | `noise_session_tests` |
| 4 E2EE framing | 1, 4 | `frame_codec_tests` (both langs) |
| 5 transport transparency | 5, 6 | `path_agnostic_suite.ts` |
| 6 route ranking + migration | 5 | `route_migration_tests` |
| 7 cursor resume + budgets | 3, 5 | `cursor_resume_tests` |
| 8 idempotent commands over migration | 5 | `route_migration_tests` (in-flight) |
| 9 honest connection states | 7 | `connection_status.test.ts` |
| 10 zero-knowledge on-path | 1, 5 | `packet_capture_tests` (shared w/ D7-3) |
| 11 perf budgets | 5, 8 | `mobile_soak.ts` |

## Risks & Mitigations

- **Cross-language crypto drift (Rust vs TS XChaCha20/Noise).** Mitigation:
  generated test vectors as a CI gate in both directions (D1); QuickCrypto
  adoption decision documented with vectors as proof either way.
- **mDNS on Android is unreliable across OEMs.** Mitigation: discovery is
  an accelerator, not a dependency — manual host entry + Tailscale +
  relay paths all work without mDNS (documented in the flow's fallback
  copy); the 1 s budget applies where discovery works.
- **OS background networking kills sockets unpredictably.** Mitigation: the
  design *expects* dead sockets — wake = cursor resume (D5), not socket
  resurrection; D7-5's push triggers are the wake source; the soak suite
  simulates the worst cases.
- **D7-3's relay lands late.** Mitigation: D6's loopback relay fake keeps
  every client-side behavior testable now; only production relay latency/
  budget verification waits for D7-3 (explicitly split in the suites).
- **Migration storms (flappy paths).** Mitigation: hysteresis + cooldown
  (5 s) in the route manager; the state machine debounces before
  `TRANSPORT.SWITCHED` fires.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–3 | daemon frame/noise/transport + gap wiring | 2.0 |
| 4–5 | client-runtime frame/noise/connection + route manager | 1.5 |
| 6–7 | transports + status twin | 1.0 |
| 8–9 | conformance/soak suites + D7-1 harness integration | 1.5 |
| **Total** | | **6.0** (story estimate: 6–8 days) |
