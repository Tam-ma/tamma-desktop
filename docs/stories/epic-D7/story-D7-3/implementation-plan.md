# Implementation Plan — Story D7-3: Cloudflare Workers/DO E2EE Relay & Offline Holding

## Scope & Deliverable

When this story is done, `apps/relay` deploys a Cloudflare Worker + per-host
Durable Object relay that: routes devices/hosts into their host DO; forwards
only opaque, bounded (≤ 1 MiB) E2EE frames (no decrypt capability — proven by a
forbidden-API static gate + the shared packet-capture suite); **hibernates**
idle WebSocket pairs via the Hibernation API and restores them without loss;
**holds** offline device→host frames (commands/prompts/webhook triggers) in
per-device FIFOs with 24 h TTL + `command_id` dedupe, delivering in order on
host reconnect with honest `held/delivered/expired/refused` states; issues
**content-free push wake triggers** on hold arrival; supports the **relay
pairing path** (D7-1's QR hint); and exposes counters-only observability.
D7-2's `RelayTransport` swaps its loopback fake for this endpoint; the daemon
gains the relay client (reconnect + held ingestion).

## Pre-Reading

- `docs/stories/epic-D7/story-D7-3/D7-3-cloudflare-workers-do-e2ee-relay-and-offline-holding.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §7 (content-free push), §8
  (transport states), §5.2 (queue taxonomy — expiry rendering)
- `docs/architecture/SYSTEM-DESIGN.md` §1, §2 ADR-D5 (Saqr + T3 Connect
  synthesis), §5 (frame bounds, idempotency), §6.3
- `docs/spec/PRODUCT-SPEC.md` §3.4, §5 (relay guarantee row)
- Cloudflare docs: Durable Objects + SQLite, WebSocket Hibernation API,
  wrangler/miniflare (current API shapes — verify at implementation time)
- Saqr's DO SQLite + hibernation posture and T3 Connect's offline holding +
  dedup design (the named inspirations)
- Sibling plans: D7-1 (pairing hint + registry mirror), D7-2 (frame format,
  relay client interface, packet-capture suite owner), D2 (daemon relay
  client + receipts), D7-5 (wake-trigger consumer)

## Design Decisions

- **D1 — Worker stateless, DO is the mailbox.** The ingress Worker
  authenticates (DPoP-lite at the edge: device key check against the DO-
  mirrored allowlist — full DPoP validation stays daemon-side; the edge
  check is a cheap refusal gate, AC10), routes by `hostId`, and owns
  nothing. The DO owns: presence (host socket hibernation state), device
  sessions, per-device hold FIFOs + dedupe maps, counters.
- **D2 — Held frames are a typed subset.** Hold eligibility is explicit on
  the frame header (`holdable: true` set by the client for commands/
  prompts/webhook triggers; never for streams — a PTY stream to an offline
  host is refused, not held). The DO never guesses.
- **D3 — Dedupe is keyed by `command_id`** (UUIDv7) in a per-device map
  persisted in the DO's SQLite; the map prunes on delivery-ack + host
  confirmation. The daemon-side `command_receipts` remains the execution
  at-most-once guard (two layers, one key) — the ambiguous-loss test drives
  exactly the seam between them (AC7).
- **D4 — TTL + receipts.** Held frames carry `expiresAt = arrivedAt + 24h`;
  a lazy sweep (on access + timer) expires them and writes an expiry
  receipt (persisted until the phone acks + 24 h). The phone's hold-state
  query returns the honest four-state set; expiry renders through D7-5's
  queue taxonomy (`failed: expired`).
- **D5 — Wake triggers are content-free and rate-limited.** On holdable-
  frame arrival while host-offline: one wake request per host per cooldown
  window (60 s) to the daemon-registered trigger sender (APNs/FCM via the
  daemon's stored push tokens; the relay only knows an opaque wakeCode +
  the trigger endpoint reference). Payload: `{wakeCode}` — inspected by
  the shared suite (AC8).
- **D6 — Device allowlist is host-authoritative, mirrored.** The daemon
  pushes registry updates (pair/revoke from D7-1) to its DO over the
  authenticated host channel; the DO's allowlist is a cache — an
  out-of-date entry fails closed (host re-confirmation on connect), never
  open.
- **D7 — Static opacity gate.** CI scan over `apps/relay/**`: forbid
  decrypt-capable imports, forbid frame-body access outside the forwarding
  function's opaque pass-through, forbid content-bearing logs (marker-
  string test on top). Allow-list entries require justification comments —
  same posture as the motion lint.
- **D8 — miniflare-first development.** All CI tests run against miniflare
  (real DO semantics, hibernation included); a staged production deploy
  (`relay-staging` worker) runs the soak + capture suites before the
  production URL enters the QR hint rotation.

## Implementation Steps

1. **CREATE `apps/relay/wrangler.toml` + `src/worker.ts`** — ingress
   routing, edge auth gate, rate-limit pre-checks, DO binding
   (`HostMailbox` per `hostId`).
2. **CREATE `apps/relay/src/host-do.ts`** — the Durable Object: WebSocket
   pair management with **Hibernation API** (serialize/deserialize pair
   state), frame forwarding (bounded, opaque), per-device hold FIFOs +
   dedupe maps + TTL sweep (SQLite statements), hold-state query API,
   wake-trigger emission (D5), counters, allowlist mirror (D6).
3. **CREATE `apps/relay/src/schema.sql`** — DO SQLite: `held_frames
   {id, device_id, dedupe_key, arrived_at, expires_at, delivered_at,
   expired_receipt_at, body BLOB}` + `dedupe_map` + `allowlist` +
   `counters`; delivered/expired pruning jobs.
4. **CREATE `packages/contracts/src/rpc/relay.ts`** — relay wire contracts:
   `RelayFrame {v, hostId, deviceId, holdable, body: opaque}` (≤ 1 MiB),
   `HoldState {state: 'held'|'delivered'|'expired'|'refused', arrivedAt,
   expiresAt}`, `WakeTrigger {wakeCode}`, typed error codes
   (`FRAME_TOO_LARGE`, `RATE_LIMITED`, `QUEUE_FULL`, `DEVICE_UNKNOWN`,
   `HOST_REVOKED`); shared with the daemon + phone clients.
5. **CREATE `crates/tammad/src/remote/relay_client.rs`** — the daemon-side
   relay connection: authenticated host attach, held-frame ingestion
   (order-preserving), delivery acks, registry mirror pushes, push-trigger
   sender registration (APNs/FCM token + endpoint refs), reconnect
   backoff. Integrates with D2's receipts + D7-2's `Transport` interface
   (replacing the loopback fake — lockstep MODIFY noted in D7-2's plan).
6. **CREATE the phone-side hold-state query** in
   `packages/client-runtime` (rides D7-2's `Connection.call`) — surfaces
   held/expired states to D7-5's queue UI.
7. **CREATE `apps/relay/tests/`** (miniflare/vitest-pool-workers) — the
   suites below + the forbidden-API gate script + marker-string log scrub.
8. **CREATE `apps/relay/ops/`** — wrangler CI deploy (staging → prod),
   counters dashboard notes, the versioned privacy-statement doc the
   mobile Settings renders (AC12).
9. **Run the shared packet-capture + soak suites** against staging; record
   results in `story-D7-3/verification.md`.

## Data & Schemas

- **DO SQLite** (`host-do` per host): as in step 3 — all frame bodies are
  opaque ciphertext BLOBs; no plaintext columns by construction.
- **Wire:** step 4's contracts; frames ≤ 1 MiB; hold-state queries
  paginated (50/page).
- **Daemon:** no new SQLite tables (receipts already exist); in-memory
  relay client state. Registered push sender refs live in the OS
  keychain-backed config (no tokens in SQLite).

## Events

- **Daemon-side (DCB, remote-origin transparency):**
  `RELAY.SESSION.ATTACHED`/`DETACHED`, `RELAY.HOLD.DELIVERED {count,
  oldestArrivedAt}`, `RELAY.HOLD.EXPIRED {count}` (host-side audit list,
  AC6), `TRANSPORT.ESTABLISHED/SWITCHED/LOST` (D7-2's family, path
  `relay`).
- **Relay-side:** counters only (no event stream, no content) —
  `RELAY.FRAME.FORWARDED`-style *daemon-visible* aggregates come from the
  counters API, rendered in diagnostics.
- **Phone-side:** hold-state changes feed the offline queue's
  `delivered/expired` transitions (D7-5 consumes; taxonomy shared).

## TDD Test Plan

miniflare (vitest-pool-workers) for the Worker/DO; Rust tests for the
daemon relay client; shared suites with D7-2/D7-5.

- **`host_isolation.test.ts`** — two DOs, two host/device pairs: a byte-
  marker planted in host A's frames never appears in host B's DO state or
  socket output. **AC1.**
- **`opacity_gate.test.ts`** — forbidden-API scan passes clean; a planted
  `crypto.decrypt`-shaped import fails the gate (canary); marker strings
  in frames absent from logs + DO dumps (beyond ciphertext). **AC2/11.**
- **`bounds.test.ts`** — > 1 MiB frame → `FRAME_TOO_LARGE`; rate-limit
  storm → typed `RATE_LIMITED`; queue-depth cap → `QUEUE_FULL` honest
  refusal (no drop). **AC3/10.**
- **`hibernation.test.ts`** — idle pair hibernates (state serialized);
  frame arrives → wake → delivered, zero loss; scripted
  idle-then-deliver × 50 cycles; counters show flat billable profile.
  **AC4.**
- **`holding.test.ts`** — host offline: holdable frames FIFO + TTL set;
  duplicate command_id collapses (one delivery); non-holdable stream frame
  → typed refusal; hold-state query returns the four states truthfully.
  **AC5/6.**
- **`expiry.test.ts`** — fake-clock 24 h: frames expire; expiry receipts
  persist; phone query renders `expired`; host reconnect sees the audit
  list; receipts prune after ack + 24 h. **AC6.**
- **`reconnect_delivery.test.ts`** — host reconnect: in-order delivery +
  acks; the ambiguous-loss scenario (ack lost, phone re-sends) → DO dedupe
  collapses + daemon receipts return the original receipt — end-to-end
  at-most-once execution. **AC7.**
- **`wake_triggers.test.ts`** — hold arrival (host offline) → exactly one
  wake request per cooldown window; payload is `{wakeCode}` (content-
  free assertion — shared suite with D7-5). **AC8.**
- **`relay_pairing.test.ts`** — D7-1's transcript over the relay (miniflare
  + harness): hint → attach → SAS → approval delivered through the DO →
  session established. **AC9.**
- **`allowlist.test.ts`** — unregistered device → `DEVICE_UNKNOWN`;
  revoked device → `HOST_REVOKED`; stale mirror entry fails closed until
  host re-confirms. **AC10.**
- **`relay_client_tests` (Rust)** — attach/reconnect/ingestion/acks against
  a miniflare-backed fixture; registry mirror push; backoff behavior.
- **`soak.test.ts`** — simulated abusive day (rate storms, queue fills,
  TTL churn): DO memory + SQLite bounded; counters recorded as the cost
  estimate input. **AC10/11.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 per-host DO isolation | 2 | `host_isolation.test.ts` |
| 2 opaque forwarding only | 2, 7 | `opacity_gate.test.ts` + shared capture suite |
| 3 bounded frames + rate limits | 1, 2 | `bounds.test.ts` |
| 4 WebSocket Hibernation | 2 | `hibernation.test.ts` |
| 5 holding semantics + dedupe | 2, 3 | `holding.test.ts` |
| 6 honest hold states + TTL | 3, 4 | `expiry.test.ts`, `holding.test.ts` |
| 7 reconnect delivery + at-most-once | 5 | `reconnect_delivery.test.ts` |
| 8 content-free wake triggers | 2 | `wake_triggers.test.ts` (shared) |
| 9 relay pairing path | 2, 5 | `relay_pairing.test.ts` |
| 10 abuse/correctness bounds + auth | 1, 2, 6 | `allowlist.test.ts`, `soak.test.ts` |
| 11 observability without content | 2, 8 | markers in `opacity_gate`/`soak` |
| 12 deployment + privacy statement | 8 | staging capture results + doc render |

## Risks & Mitigations

- **Hibernation API edge cases (pair state bugs).** Mitigation: the × 50
  cycle test + boring state serialization; any loss across hibernate is a
  release blocker, not a backlog item.
- **Exactly-once temptation.** Mitigation: the design states at-most-once
  execution (two dedupe layers, one key); the ambiguous-loss test pins the
  honest behavior — resist "just once more" retries at the relay.
- **Cloudflare API churn (DO/hibernation shapes).** Mitigation: miniflare
  version pinned; contract tests isolate the DO's SQL + state machine
  from API surface changes; verify current API shapes at implementation
  (Pre-Reading note).
- **Edge auth vs full DPoP (split brain).** Mitigation: documented split
  (edge = allowlist + cheap check; daemon = full DPoP + governance); the
  DO never treats the edge check as authorization for anything but
  routing.
- **Staging costs/keys in CI.** Mitigation: CI runs miniflare only;
  staging deploy is a scheduled pipeline with the capture/soak suites —
  production rotation gated on those results.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–3 | worker + DO + schema | 2.0 |
| 4–5 | wire contracts + daemon relay client | 1.5 |
| 6–7 | phone hold-state + relay test suites | 2.0 |
| 8–9 | ops/deploy + shared suites on staging + verification doc | 1.5 |
| **Total** | | **7.0** (story estimate: 7–9 days) |
