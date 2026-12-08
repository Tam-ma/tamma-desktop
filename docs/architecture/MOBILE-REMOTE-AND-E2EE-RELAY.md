# Mobile Remote Companion and End-to-End Encrypted Relay

**Status:** Implemented for native iOS/Android companions over LAN WebSocket and the Cloudflare relay. Tailscale/Cloudflare Tunnel connectors, hosted push delivery, and user-facing recovery remain incomplete; see [§10](#10-not-built-yet).

**Owner:** Epic D7, using D2's daemon command, event, and read-model contracts

The mobile companion pairs with a particular `tammad` host and uses a restricted set of the same daemon commands and read models as desktop. The implemented remote entry point is the gateway in [`crates/tammad/src/ipc/gateway`](../../crates/tammad/src/ipc/gateway), not the local IPC socket. The Cloudflare relay routes encrypted payloads and can hold selected offline commands; it does not terminate the application's end-to-end encryption.

The authoritative wire details are in [Mobile transport v1](../spec/MOBILE-TRANSPORT.md). The task-oriented introduction is in the [Mobile Companion guide](../guides/MOBILE-COMPANION.md).

## 1. Built topology and trust boundaries

```text
iOS / Android native app
  ├─ direct ws://<desktop>:<port>/saqr ───────────────┐
  └─ wss://<relay>/v1/hosts/<host-handle>/connect     │
                         │                            │
                         ▼                            ▼
              Cloudflare Worker + per-host Durable Object
                         │ opaque encrypted envelopes │
                         └────────────┬───────────────┘
                                      ▼
                         tammad remote WebSocket gateway
                                      │
                         explicit remote method allowlist
                                      │
                         daemon workflows / threads / store
```

| Component | Owns | Can observe |
|---|---|---|
| Host `tammad` | Device registry and generations, approvals, remote authorization, command execution and receipts, event projections, application decryption | Authorized command plaintext and local workspace state |
| Mobile app | Device signing and session keys, verified host bundle, encrypted local pairing state, offline queue, last applied event cursor | Data returned by the host and data previously cached on the phone |
| Cloudflare Worker / per-host Durable Object | Socket routing, host allocation generation, encrypted-frame holding, retry and expiry | Routing handles, device/host identifiers, frame type and dedupe key, public proof material, connection times, sizes, and queue metadata |
| Desktop Settings → Devices | Local transport settings, QR creation, pending approval, device list, revocation | Local pairing and device state |

The LAN and relay are treated as hostile transport. Route hints are not trusted as identity: the phone verifies the signed host bundle against the QR pins before pairing, and every live command uses an authenticated session. Relay routing identity and the logical host identity used by the session are deliberately separate ([transport specification](../spec/MOBILE-TRANSPORT.md#discovery-and-pairing)).

Both native apps use `crates/tamma-saqr-ffi` for pairing, Noise IK, DPoP, envelope sealing, and command framing. Their pure Swift/Kotlin implementations are test references, not production substitutes for the Rust cryptography. See the [iOS](../../apps/ios/README.md#the-two-bridges) and [Android](../../apps/android/README.md#rust-core-over-uniffi-jna) bridge documentation.

## 2. Desktop configuration and published routes

Remote access is daemon-wide and opt-in. Repository-scoped configuration does not open a listener. `remote.config.get` resolves the `remote` section, while `remote.config.set` validates and replaces the complete document, writes it with `config.set_local`, and wakes the transport supervisor ([`gateway/mod.rs:32-118`](../../crates/tammad/src/ipc/gateway/mod.rs#L32-L118)).

| Setting | Default | Implemented behavior |
|---|---|---|
| `remote.lan.enabled` | `false` | Starts or stops the LAN WebSocket listener. |
| `remote.lan.bind` | `0.0.0.0` | Selects the listener bind address. An unspecified address is replaced with a non-loopback interface address for advertisement. |
| `remote.lan.port` | `47321` | Selects the port; port `0` chooses a free port. The actual bound address is published. |
| `remote.relay.enabled` | `false` | Starts or stops the outbound host relay connector. |
| `remote.relay.url` | `https://tamma-relay.tamma.workers.dev` | Selects the relay origin. TLS is required except for loopback development endpoints. |

Changes tear down and rebuild the configured transport tasks; the LAN bind loop retries failures, and the relay reconnects with bounded exponential backoff and jitter ([`gateway/mod.rs:120-159`](../../crates/tammad/src/ipc/gateway/mod.rs#L120-L159), [`gateway/relay.rs:27-40`](../../crates/tammad/src/ipc/gateway/relay.rs#L27-L40)).

For LAN, the host:

- listens for WebSocket upgrades at `/saqr` and rejects browser-originated upgrades carrying an `Origin` header;
- advertises `_tamma-saqr._tcp.local.` with `path=/saqr` over mDNS when available;
- publishes the actual `ws://<address>:<port>/saqr` route for pairing QR hints;
- limits messages and frames to 1 MiB and accepts at most 64 concurrent sockets ([`gateway/mod.rs:174-215`](../../crates/tammad/src/ipc/gateway/mod.rs#L174-L215)).

The desktop panel exposes the two user-facing switches as **Allow phones on local network** and **Use Tamma relay when away**, plus an optional relay URL override ([`DevicesSettingsPanel.svelte:509-585`](../../apps/desktop/src/lib/components/settings/DevicesSettingsPanel.svelte#L509-L585), [`catalog.en.ts:490-505`](../../apps/desktop/src/lib/i18n/catalog.en.ts#L490-L505)).

## 3. Pairing, approval, and revocation

### Invitation and provisional pairing

`device.pair.start` creates a single-use invitation with a maximum five-minute lifetime. The `tamma://pair?v=1` URI contains the logical host ID, signing and session-key fingerprints, the invitation and expiry, and route hints for currently published routes ([`service.rs:701-756`](../../crates/tamma-saqr/src/service.rs#L701-L756)).

The phone then:

1. fetches the signed host bundle with operation `0x01`;
2. verifies it against the QR fingerprints and creates a provisional pairing session;
3. displays the four-character Crockford short authentication string (SAS);
4. sends the pairing request with operation `0x02`, binding the device keys and proof to the pairing transcript;
5. retries session open with operation `0x03` while approval is pending, until approval, rejection, or expiry.

The host enforces a global provisional rate limit, per-invitation attempt limits, host-clock expiry, key binding, and proof replay checks ([`service.rs:759-925`](../../crates/tamma-saqr/src/service.rs#L759-L925)). Only local IPC can list pending requests, approve, reject, or revoke devices; none is in the remote allowlist.

### Desktop approval

The desktop shows the pending phone, its four-character **Verification code**, and **Approve** / **Reject** actions. Approval sends the displayed code to `device.pair.approve`; a mismatch closes the request without pairing. Successful approval consumes the invitation, activates the device with a new generation, provisions its envelope secret, and bumps the relay allowlist generation in one transaction ([`service.rs:975-1104`](../../crates/tamma-saqr/src/service.rs#L975-L1104), [`DevicesSettingsPanel.svelte:337-427`](../../apps/desktop/src/lib/components/settings/DevicesSettingsPanel.svelte#L337-L427)).

### Revocation

`device.revoke` marks the device revoked and advances its generation, deletes its envelope keys, closes pending pairing requests, updates the relay allowlist, removes live sessions, and forgets proof replay state. Existing held ciphertext consequently cannot be opened by the host. A revoked phone must complete pairing again ([`service.rs:1739-1793`](../../crates/tamma-saqr/src/service.rs#L1739-L1793)). The desktop requires confirmation before calling this local operation ([`DevicesSettingsPanel.svelte:587-699`](../../apps/desktop/src/lib/components/settings/DevicesSettingsPanel.svelte#L587-L699)).

## 4. Live LAN protocol

Each physical connection owns at most one authenticated session. The fixed binary operations are:

| Operation | Purpose |
|---|---|
| `0x01` | Fetch the signed host bundle. |
| `0x02` | Submit a provisional pairing request. |
| `0x03` | Open a fresh authenticated session for an approved device. |
| `0x04` | Send authenticated command records and receive encrypted replies. |
| `0x05` | Host-to-phone encrypted event page after a subscription; phone requests do not use this operation. |
| `0xFF` | ASCII error code reply. |

Operations `0x01`–`0x04` use one binary WebSocket message per operation. Command payloads are split into bounded authenticated records, with a 1 MiB application-frame ceiling and bounded reassembly. Replies repeat the request operation. Oversized replies close the session instead of truncating ciphertext ([`gateway/mod.rs:216-370`](../../crates/tammad/src/ipc/gateway/mod.rs#L216-L370), [`service.rs:1367-1478`](../../crates/tamma-saqr/src/service.rs#L1367-L1478)).

Live commands carry a UUIDv7 command ID and a fresh proof bound to the approved device key and channel. The host rechecks device admission and generation before execution. Mutation receipts are durable per device and command ID, so an ambiguous retry returns the original receipt with `duplicate:true`; read-only methods are not receipted ([`service.rs:1531-1621`](../../crates/tamma-saqr/src/service.rs#L1531-L1621)).

## 5. Relay connector and offline holding

The desktop's relay connector opens an outbound TLS WebSocket as `role=host`, presents a host proof and `x-tamma-allowlist-generation`, and requires a valid versioned host hello before publishing the route. It then:

- sends `allowlist.sync` whenever the device registry generation changes;
- publishes live pairing intents and sends `hold.sync`;
- maintains heartbeat timers and reconnects on failure or stale allowlist errors;
- keeps a separate `Channel` and authenticated session per device;
- wraps replies and subscribed event pages in relay envelopes;
- accepts only pairing operations in pairing frames and session/command operations in command frames ([`gateway/relay.rs:42-187`](../../crates/tammad/src/ipc/gateway/relay.rs#L42-L187), [`gateway/relay.rs:190-245`](../../crates/tammad/src/ipc/gateway/relay.rs#L190-L245)).

The relay uses one SQLite-backed Durable Object per host, WebSocket Hibernation, per-device FIFO holding, `(deviceId, dedupeKey)` dedupe, and a 24-hour hold TTL. It reads the routing header but forwards or stores the encrypted body unchanged ([`host-do.ts:1-18`](../../packages/saqr-relay/src/host-do.ts#L1-L18), [`protocol.ts:32-35`](../../packages/saqr-protocol/src/protocol.ts#L32-L35)).

Only `orc.prompt` and `orc.steer` are holdable while the host is offline. For these commands, the phone seals the command, expected device generation, command ID, routing, and expiry in an end-to-end encrypted envelope. The relay acknowledges storage, not execution. After reconnect, the host validates both routing layers, decrypts and reauthorizes the command, executes it through the same deduplicating commit path, returns a sealed receipt, and only then acknowledges the held frame for removal ([`service.rs:1624-1732`](../../crates/tamma-saqr/src/service.rs#L1624-L1732), [`gateway/relay.rs:202-219`](../../crates/tammad/src/ipc/gateway/relay.rs#L202-L219)).

Every other remote method returns `REMOTE.LIVE_REQUIRED` if submitted for offline holding. A relay delivery receipt therefore must not be presented to the user as proof that a prompt ran; the authenticated host receipt is the execution confirmation.

## 6. Remote command allowlist and no-terminal boundary

The gateway does not accept arbitrary local IPC method names. It maps a closed set of remote aliases to daemon handlers, and host governance still applies to their execution ([`ipc/saqr.rs:114-230`](../../crates/tammad/src/ipc/saqr.rs#L114-L230)).

| Remote methods | Delivery |
|---|---|
| `orc.prompt`, `orc.steer` | Live or end-to-end encrypted relay holding |
| `device.list`, `remote.ping`, `orc.stop`, `thread.list`, `thread.read`, `inbox.list`, `task.respond`, `workflow.list`, `workflow.read`, `diff.read`, `quota.read`, `events.resume`, `command.status` | Live only |
| Anything else, including pairing approval, revocation, configuration, and backup | `REMOTE.METHOD_FORBIDDEN` |
| Terminal-, shell-, TTY-, or PTY-shaped methods | `REMOTE.PTY_FORBIDDEN` |

This table is implemented directly in [`allowlist.rs:21-81`](../../crates/tamma-saqr/src/allowlist.rs#L21-L81). **A raw mobile terminal is intentionally excluded, not deferred.** The local desktop/CLI PTY lease is not exposed to a remote phone.

## 7. Event resume, pushed updates, and `hostName`

`events.resume` accepts `storeId` and `after_seq`. The host returns sequence/type invalidations and a new cursor. An unknown store, a cursor ahead of the host, or a gap greater than 128 events returns `snapshot:true`; the phone then refreshes its screen data through the normal read methods rather than treating event payloads as full projections ([`ipc/saqr.rs:124-150`](../../crates/tammad/src/ipc/saqr.rs#L124-L150)).

Two live consumption modes are built:

- **Polling:** sequential `events.resume` commands with the last applied cursor. Android uses sequential polling and refreshes its five surfaces ([Android live transport](../../apps/android/README.md#live-transport-pairing--discovery)).
- **Subscription:** `events.resume` with `subscribe:true` returns the initial page, then the host sends subsequent encrypted pages as operation `0x05` on LAN or `frameType:event` on the relay. A later non-subscribing resume cancels the subscription. iOS subscribes from its saved cursor ([`service.rs:1472-1528`](../../crates/tamma-saqr/src/service.rs#L1472-L1528), [`gateway/mod.rs:237-286`](../../crates/tammad/src/ipc/gateway/mod.rs#L237-L286), [iOS pairing and reconnect](../../apps/ios/README.md#pair-and-reconnect)).

`device.list` returns the device rows and a top-level `hostName`, so phone screens can label the paired computer without inferring it from a network address. A paired device receives each row through a named-field allowlist (`deviceId`, `label`, `platform`, `status`, `approvedAt`, `lastSeenAt`): key material, a peer's route and any field a later change adds stay on the computer ([`allowlist.rs`](../../crates/tamma-saqr/src/allowlist.rs), `device_list_reply`). `hostName` is the person's own label for the computer (`remote.host_label`), or "This computer" when unset; the OS computer name is never sent, and the same label is what `device.peer.connect` offers another computer.

## 8. Native companion surfaces and local state

The production clients are native apps in this monorepo:

- **iOS/iPadOS:** Swift 6 and SwiftUI, with compact and multi-column adaptive layouts, Keychain/Secure Enclave key protection, offline queue, Live Activities, widgets, and on-device speech support ([iOS README](../../apps/ios/README.md)).
- **Android:** Kotlin, Jetpack Compose, Material 3 Adaptive, Jetpack WindowManager foldable postures, Android Keystore protection under `noBackupFilesDir`, offline queue, Live Updates, widgets, and speech support ([Android README](../../apps/android/README.md)).

Both expose five live surfaces: Inbox, conversation threads/chat, Workflows and paged diffs, Quotas/Usage, and Settings. Their empty and unavailable states come from host results rather than demo data. Both show waiting items as **Unsent — sends on reconnect**. Local queue retries preserve the command ID; holdable commands may additionally use sealed relay delivery, while live-only commands report that they could not be applied.

No remote surface or allowlisted command exposes a terminal. Folding or changing the Android posture preserves the session, draft, selections, diff position, queue, and connection generation rather than recreating the activity ([Android foldable continuity](../../apps/android/README.md#foldable-postures)).

## 9. Distribution automation and supporting APIs

### Mobile builds

- The iOS workflow tests the Rust/Swift bridge and simulator app on changes. A manual run on `main` can archive and upload TestFlight only when all Apple signing, App Store Connect, and provisioning credentials are present; otherwise it skips with a notice ([`mobile-ios.yml:28-114`](../../.github/workflows/mobile-ios.yml#L28-L114)).
- The Android workflow runs JVM and app tests. On `v*` tags or requested manual release builds, it builds native libraries and release packages. Complete signing and Play credentials produce a signed AAB and an internal-track draft upload; missing credentials skip Play. On `v*` tags it attaches a signed APK when possible and an explicitly `-unsigned.apk` otherwise ([`mobile-android.yml:129-246`](../../.github/workflows/mobile-android.yml#L129-L246)).

These workflows are distribution mechanisms, not evidence that a store build or APK is currently published.

### Host recovery primitives exist, but no companion recovery UI

Local-only `backup.export` and `backup.restore` are implemented with Argon2id and XChaCha20-Poly1305. Backups can include a host-signed approval registry; restore requires local confirmation, invalidates old sessions and invitations, and preserves revocations ([`service.rs:1811-2010`](../../crates/tamma-saqr/src/service.rs#L1811-L2010), [`backup.rs`](../../crates/tamma-saqr/src/backup.rs)). These methods are not remote-allowlisted and are not exposed by the desktop Devices panel or either phone UI.

### Wake hooks exist, but hosted push is not wired end to end

The host can create a content-free `{ wakeCode }` hint for an admitted device ([`service.rs:1796-1808`](../../crates/tamma-saqr/src/service.rs#L1796-L1808)). The relay also has optional `PUSH_GATEWAY_URL` / `PUSH_GATEWAY_TOKEN` support that forwards only an endpoint reference and wake code to an external push gateway; without a configured gateway its push trigger is a no-op ([`push.ts:1-42`](../../packages/saqr-relay/src/push.ts#L1-L42), [`host-do.ts:117-125`](../../packages/saqr-relay/src/host-do.ts#L117-L125)). The built desktop relay connector does not register wake routes or emit wake triggers, and there is no complete daemon-operated APNs/FCM gateway in this slice. Local notifications, Live Activities, and Live Updates must not be described as proof of hosted push delivery.

## 10. Not built yet

The following items appeared in the earlier proposal but are not complete product features in the built companion:

- **Tailscale and Cloudflare Tunnel routes.** Shared route models and phone route selectors can represent these route kinds, but the implemented host supervisor configures only LAN and relay. There is no Tailscale discovery or `cloudflared` connector publishing authenticated routes into desktop pairing QR codes ([`gateway/mod.rs:120-159`](../../crates/tammad/src/ipc/gateway/mod.rs#L120-L159)).
- **Hosted APNs/FCM push notifications.** Content-free wake contracts and optional relay forwarding hooks exist, but device-token registration, desktop wake generation, and the credentialed push gateway are not connected into an end-to-end user feature.
- **User-facing backup and recovery.** The encrypted local backup/restore APIs exist, but there is no desktop or mobile flow for selecting, exporting, importing, or restoring a recovery package.
- **Public store distribution.** TestFlight and Play internal-track automation exists, subject to credentials and tester access; this is not a public App Store or Google Play listing. APK availability depends on the assets attached to each versioned GitHub Release.

## 11. Verification references

- Wire contract and error behavior: [Mobile transport v1](../spec/MOBILE-TRANSPORT.md).
- Gateway integration map: [Mobile gateway integration](../investigations/mobile-gateway.md).
- Adversarial coverage and known design trade-offs: [Mobile gateway tests](../investigations/mobile-gateway-tests.md). Its recorded runs cover pairing misuse, replay, frame bounds, allowlist refusal, revocation, event resume, relay identity substitution, and held-envelope routing; those results are evidence for the recorded revision, not a substitute for rerunning tests on later changes.
- Platform implementation notes: [iOS transport](../investigations/ios-transport.md) and [Android transport](../investigations/android-transport.md).
- Desktop pairing design and implementation plan: [Desktop pairing UI](../investigations/desktop-pairing-ui.md).
