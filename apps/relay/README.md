# @tamma/relay — Zero-Knowledge E2EE Relay (Story D7-3)

A Cloudflare Workers + per-host Durable Objects relay. It forwards **only opaque, bounded (≤ 1 MiB) E2EE frames** between a paired phone and its `tammad` host, and **honestly holds** offline device→host commands for up to 24 h. The relay can see timing, sizes and counts. It has no code path that can read content: see [PRIVACY.md](./PRIVACY.md) and the [opacity gate](./scripts/opacity-gate.ts).

Design references: [MOBILE-REMOTE-AND-E2EE-RELAY](../../docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md) §5, [story](../../docs/stories/epic-D7/story-D7-3/D7-3-cloudflare-workers-do-e2ee-relay-and-offline-holding.md), [implementation plan](../../docs/stories/epic-D7/story-D7-3/implementation-plan.md).

## Architecture

```
phone ──WSS──┐                         ┌── HostRelayDO (one per hostId) ─────────────┐
             ├─▶ Worker (stateless) ──▶│ socket attachments (role, deviceId)         │
host  ──WSS──┘   route + DPoP check    │ SQLite: held_frames · allowlist · revoked   │
                 idFromName(hostId)    │         pairing_intents · dpop_jti · meta   │
                                       │ alarms: TTL sweep + pruning                 │
                                       └── wake ──▶ push gateway ({ wakeCode } only) ┘
```

- **Worker** (`src/worker.ts`): parses `/v1/hosts/:hostId/connect?role=host|device|pairing`, verifies the DPoP proof (signature, `htm`/`htu`, `iat`) and builds a *fresh* header set for the DO, so client-supplied internal headers are dropped. It holds no state.
- **HostRelayDO** (`src/host-do.ts`): the host's mailbox. It uses the WebSocket Hibernation API (`ctx.acceptWebSocket`, `webSocketMessage/Close/Error`), keeps routing in socket attachments plus SQLite, and lets the runtime answer `ping` → `pong` without waking.
- **Identity:** `hostId` is the host key's RFC 7638 thumbprint, so only that key can attach as host. Devices must appear in the host-mirrored allowlist with a matching key thumbprint. A provisional pairing device is identified by its key thumbprint.

## Wire protocol v1

**Binary = opaque frame** (`src/envelope.ts`):

```
"TR" | version(1) | headerLen(u16 BE) | header JSON | ciphertext …
header = { v, hostId, deviceId, frameType, holdable, commandId?, dedupeKey? }   (≤ 2 KiB, unknown keys refused)
```

The relay reads only the header and forwards or holds the **original bytes** unchanged.

**Text = control JSON** (`src/protocol.ts`). Control messages carry no ciphertext and no content:

| From | Messages |
|---|---|
| host | `hold.sync`, `ack`, `allowlist.sync`, `allowlist.revoke`, `pairing.open/approve/close`, `wake.register/clear`, `diag.query` |
| device | `hold.query` (by key or paginated, 50/page), `receipt.ack` |
| relay | `hello`, `error {code}`, `hold.receipt`, `hold.states`, `hold.flush`, `hold.expired` (host audit), `ack.result`, `pairing.approved`, `diag` |

Typed error codes: `FRAME_TOO_LARGE`, `RATE_LIMITED` (+`retryAfterMs`), `QUEUE_FULL`, `DEVICE_UNKNOWN`, `HOST_REVOKED`, `DPOP_INVALID`, `DPOP_REPLAYED`, `ALLOWLIST_STALE`, `HOST_OFFLINE`, `DEVICE_OFFLINE`, `NOT_HOLDABLE`, `ROUTING_MISMATCH`, … Every refused frame gets an answer; nothing is dropped silently.

**Host session start:** the host connects and receives a best-effort `hello`, then sends `{"t":"hold.sync"}`. The relay answers with the expired-frame audit and flushes held frames, paged and in order. Until the sync, holdable frames are not forwarded live, which keeps per-device FIFO intact. Delivery never depends on sends made before the 101 upgrade response.

## Holding semantics

- Only `command | prompt | webhook` frames with `holdable: true` and a `commandId`/`dedupeKey` are held. A stream to an offline host is refused (`HOST_OFFLINE`), not held.
- Held frames sit in a per-device FIFO (global `seq`) with `expiresAt = arrivedAt + 24h`. They stay `held` **until the host acks**, even when forwarded live. A lost ack means redelivery on reconnect, and the daemon's `command_receipts` keeps execution at-most-once.
- A retry with the same `(deviceId, dedupeKey)` collapses to the existing row (`duplicate: true`), including after delivery (tombstone kept for the 24 h retry window).
- States: `held → delivered | expired`, or `refused` (`QUEUE_FULL`, `HOST_REVOKED`, including frames held under a rotated device key). Ciphertext is purged on any terminal state. Expiry pushes an `expired` receipt to the phone and an audit list to the host on its next sync.
- Honesty about ambiguity: receipts carry `deliveryAttempts`. A frame the relay sent but the host never acked expires with `reason: "DELIVERY_UNCONFIRMED"`, so the phone shows "check the host", never a plain "not delivered".
- Bounds: 1,000 held frames / 64 MiB per host, and 500 / 32 MiB per device. Tombstones are capped at 500 per device first (refusals evicted before delivered tombstones, unseen receipts last), then 5,000 per host. The jti cache holds 4,096 entries. Token buckets limit each device's frames, bytes, holdable frames and reconnects, plus the DO overall; buckets survive reconnects. `DEFAULT_LIMITS` holds all of these.
- Abuse: device/pairing attempts against a host that never connected create no storage, refusals cost no SQLite writes, and an optional `INGRESS_RATE_LIMITER` binding gates the Worker before DPoP verification.

## Commands

```sh
pnpm --filter @tamma/relay typecheck     # Node view + Workers-types view (incl. typecheck/workers-compat.ts)
pnpm --filter @tamma/relay test          # hermetic: no network, no Cloudflare account
pnpm --filter @tamma/relay opacity:check # static forbidden-API gate
```

Tests run on a hermetic Durable Object runtime (`test/harness/`) backed by Node's built-in `node:sqlite`. Hibernation is simulated strictly: the DO instance is discarded, and only SQLite, alarms and sockets with serialized attachments survive. `typecheck/workers-compat.ts` proves the real `@cloudflare/workers-types` shapes are assignable to the structural interfaces the relay and the fake share.

## Acceptance criteria → tests

| AC | Test |
|---|---|
| 1 per-host isolation | `test/host_isolation.test.ts` |
| 2 opaque forwarding + static gate | `test/opacity_gate.test.ts`, `test/envelope.test.ts` |
| 3 bounded frames, rate limits | `test/bounds.test.ts` |
| 4 hibernation (×50 idle-then-deliver) | `test/hibernation.test.ts` |
| 5 holding + dedupe + FIFO | `test/holding.test.ts` |
| 6 honest states + expiry receipts | `test/expiry.test.ts` |
| 7 reconnect delivery + ambiguous loss | `test/reconnect_delivery.test.ts` |
| 8 content-free wake triggers | `test/wake_triggers.test.ts` |
| 9 relay pairing path | `test/relay_pairing.test.ts` |
| 10 DPoP / allowlist / soak bounds | `test/allowlist_auth.test.ts`, `test/dpop.test.ts`, `test/soak.test.ts` |
| 11 counters only, log-scrub canaries | `test/log_scrub.test.ts`, `test/observability_privacy.test.ts` |
| 12 deploy + privacy statement | `test/observability_privacy.test.ts`, [ops/DEPLOY.md](./ops/DEPLOY.md) |
| security review regressions | `test/review_regressions.test.ts` |

## Not in this package (by design or by story split)

- The phone/daemon relay *clients* (D7-2 transport, D2 daemon relay client and `command_receipts`). The AC7 test models the daemon's receipts.
- Push rendering and Live Activities (D7-5). The relay only emits `{ wakeCode }` to the daemon-operated gateway.
- Any decryption, content inspection or per-user analytics.
