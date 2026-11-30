# Android Companion Live Transport & Pairing Investigation

## Evidence from Existing Codebase

All file paths below are relative to the repository root at commit `689ace7`.

### 1. Current Android Companion State (`apps/android`)

- **`apps/android/app/src/main/kotlin/app/tamma/companion/ui/CompanionViewModel.kt:45-66`** — Hard-codes `private val gateway = OfflineGateway`, initializes `inbox`, `orc`, `workflows`, and `settings` with `emptyList()`, leaves `diffPager = null`, and hard-codes `val route: RouteIndicator get() = RouteIndicator(RouteKind.Offline, null, session.connectionGeneration)`.
- **`apps/android/app/src/main/kotlin/app/tamma/companion/ui/OfflineGateway.kt:8-13`** — Always returns `isOnline() = false` and `SendOutcome.Unreachable("No workstation connected")`, and generates UUIDv4 via `UUID.randomUUID()` instead of RFC 9562 UUIDv7 (which `tammad` requires).
- **`apps/android/app/src/main/kotlin/app/tamma/companion/platform/AndroidKeystoreVault.kt:22-75`** — Provides hardware-backed AES-256-GCM wrapping (StrongBox with non-StrongBox fallback) via `seal(plaintext, aad)`, `open(blob, aad)`, and `destroy()`. Not yet wired to persist `SaqrSecretMaterial`, verified `HostKeyBundle`, route hints, or `SaqrSyncCursor`.
- **`apps/android/app/src/main/kotlin/app/tamma/companion/ui/screens/SettingsScreen.kt:71-84`** — `PairingSection` only renders static text (`"Scan the QR shown in Tamma Desktop..."`) in `PairingStage.Idle` with no QR scanner, manual URI paste, host bundle fetch, or approval polling.
- **`apps/android/app/src/main/kotlin/app/tamma/companion/ui/screens/QuotasScreen.kt:13-29`** — Renders static placeholder text (`"Connect a workstation to view provider limits."`) instead of binding `QuotaBar`, `Quotas.bars`, `Quotas.kpis`, `Quotas.modelBreakdown`, and `Quotas.spend`.
- **`apps/android/app/src/main/kotlin/app/tamma/companion/ui/screens/WorkflowsScreen.kt:40`** — Hard-codes `"turn-12"` when opening a workflow diff, and `CompanionViewModel.diffPager` is always `null`.
- **`apps/android/core/domain/src/main/kotlin/app/tamma/companion/domain/saqr/UniFFISaqrBridge.kt:41-289`** — Implements `SaqrBridge` over generated UniFFI bindings in `apps/android/core/domain/src/main/kotlin/uniffi/tamma_saqr_ffi/tamma_saqr_ffi.kt`. All session/pairing/DPoP/envelope UniFFI types are already generated (`SaqrDeviceKeys`, `SaqrPairingSession`, `SaqrNoiseSession`, `buildDpopProof`, `encodeRelayEnvelope`, `decodeRelayEnvelope`, `parsePairingQr`, `reconcileSyncDeltas`, `planSyncResume`).
- **`apps/android/core/domain/src/main/kotlin/app/tamma/companion/domain/surfaces/Settings.kt:51-112`** — `PairingQrParser` already parses `tamma://pair?v=1&host=...&hfp=...&nfp=...&inv=...&exp=...&r=lan:...,ts:...,cf:...,relay:...` matching `crates/tamma-saqr/src/qr.rs:97-170`.
- **`apps/android/core/domain/src/main/kotlin/app/tamma/companion/domain/foldable/ContinuityController.kt:24-124`** — Owns `CompanionSession` (surface, projectId, threadId, orcDraft, diff cursor, selectedDecisionId, queue, connectionGeneration) outside posture state so fold/unfold never recreates the Activity or touches the connection.
- **`apps/android/app/build.gradle.kts:7-46`** — `compileSdk = 36`, `minSdk = 28`, `abiFilters = ["arm64-v8a", "armeabi-v7a", "x86_64"]`, no release `signingConfig`, and no OkHttp / CameraX / ZXing dependencies yet.
- **`.github/workflows/mobile-android.yml:1-121`** — Runs `domain-jvm` (reference + live Rust UniFFI) and `android-app` (`compileDebugKotlin`, `testDebugUnitTest`, `assembleDebug`), but has no release AAB/APK signing, `scripts/build-jni-libs.sh --android`, Google Play internal track upload, or `v*` tag GitHub Release attachment.

### 2. Wire Contract & Daemon Handlers

- **`docs/spec/MOBILE-TRANSPORT.md:1-42`** — Authoritative v1 wire contract:
  - **Discovery & Pairing**: `tamma://pair?v=1` with `host` (logical host ID for Noise), `hfp`/`nfp` (Ed25519/X25519 pins), `inv` (single-use invitation), `exp` (Unix ms), and `r` (comma-separated route hints: `lan:ws://<ip>:<port>/saqr`, `relay:wss://tamma-relay.tamma.workers.dev/v1/hosts/<signing-jwk-thumbprint>/connect`). mDNS/Bonjour service type `_tamma-saqr._tcp.local.` with path `/saqr`. Relay routing uses the host handle extracted from the relay URL; Noise uses the QR logical `host`.
  - **Live Binary Messages**: One operation per binary WebSocket message, serialized one outstanding request at a time, max 1 MiB. Byte 0 = op (`0x01` host bundle, `0x02` provisional pairing, `0x03` session open, `0x04` command/reply, `0xFF` ASCII Saqr error code).
  - **Approval Loop**: Verify bundle pins via `SaqrPairingSession.new(...)`, display `sas()`, send op `0x02`, parse `pair.pending`, then poll op `0x03` with a fresh `SaqrNoiseSession.open(...)` backing off 1s–5s on `DEVICE.UNKNOWN` / `PAIRING.PENDING` until expiry.
  - **Cloudflare Relay**: Upgrade URL with `?role=device&deviceId=<id>` or `?role=pairing&pairingHandle=<b64url(sha256(inv))>` plus `DPoP` header from `build_dpop_proof` (`htm="GET"`, `htu=<https connect URL without query>`, `nowMs`, unique `jti`, `nonce=null`, `ath=null`). Live binary frames are wrapped in `encode_relay_envelope` (`v=1`, `hostId=<relayHandle>`, `deviceId=<deviceId or deviceJkt>`, `frameType=pairing|command`, `holdable=false`). Offline holdable commands (`orc.prompt`, `orc.steer`) wrap `seal_offline` output in an outer relay envelope with `frameType=command`, `holdable=true`, `commandId`, and `deviceId`; response sealed receipts open via `open_receipt`.
- **Daemon Handler Shapes**:
  - `crates/tammad/src/ipc/saqr.rs:116` — Validates `command_id` as UUIDv7.
  - `crates/tamma-saqr/src/allowlist.rs:22-37` — Exact remote method allowlist (`remote.ping`, `orc.prompt`, `orc.steer`, `orc.stop`, `thread.list`, `thread.read`, `inbox.list`, `task.respond`, `workflow.list`, `workflow.read`, `diff.read`, `quota.read`, `events.resume`, `command.status`). `orc.prompt` and `orc.steer` are `Holdable`; all others are `LiveOnly`. Terminal/PTY methods always return `REMOTE.PTY_FORBIDDEN`.
  - `crates/tamma-workflows/src/tasks.rs:240-286,450-513` — `task.inbox` returns `{tasks, pending_count}`; `task.respond` (`#[serde(deny_unknown_fields)]`) takes `{task_id, expected_revision, command_id, response, feedback?, reason?, answers?}` where `response` is `accept | reject | request_revision | escalate`.
  - `crates/tamma-threads/src/tree.rs:153-193,708-732,2063-2112` — `thread.list` returns `{threads: [...]}`; `thread.get`/`thread.read` returns `{thread, children, messages, outputs, approvals, ...}`.
  - `crates/tamma-workflows/src/engine.rs:540-609` — `workflow.list` returns `{workflows, definitions}`; `workflow.status`/`workflow.read` returns full workflow including `stages`, `open_bookmarks`, `pending_tasks`.
  - `crates/tamma-git/src/diff.rs:76-130` — `DiffPage` returns `{checkpoint_id, total_files, files: [{path, status, hunks: [{old_start, old_lines, new_start, new_lines, section, rows: [{kind, old_line, new_line, text}]}]}], next_cursor}`.
  - `crates/tamma-providers/src/hub.rs:1608-1662` & `crates/tamma-providers/src/usage.rs:24-76` — `quota.read` returns `{accounts: [{instance_id, status, windows: [{id, kind, used_percent, resets_at_ms, ...}], live, passive, plan_cap, projection}]}`.
  - `crates/tamma-saqr/src/service.rs:306-323,1120-1144` — `device.list` returns `{devices: [{deviceId, label, platform, status, lastSeenAt, approvedAt, revokedAt, activeSessions, ...}]}`.
  - `packages/saqr-protocol/src/protocol.ts:294-389` — Relay close codes (`4003` revoked, `4001` superseded, `4004` pairing closed, `4008` allowlist stale) and text control messages (`hello`, `error`, `hold.receipt`, `pairing.approved`, `pong`).

## Implementation Plan

1. **Pure-JVM Transport & Protocol Layer (`:core:domain`)**:
   - Add `kotlinx-coroutines-core` to `apps/android/core/domain/build.gradle.kts` (pure JVM).
   - `domain/transport/UuidV7.kt`: RFC 9562 UUIDv7 generator for all command IDs and DPoP JTIs.
   - `domain/transport/SaqrWire.kt`: Op framing (`0x01`–`0x04`, `0xFF`), 1 MiB cap enforcement, relay URL/handle/HTU/pairing-handle derivation, relay envelope wrapping/unwrapping, and relay control frame parsing.
   - `domain/transport/SaqrCrypto.kt`: Testable crypto session/device/pairing facade (`SaqrCryptoProvider`, `DeviceIdentity`, `PairingSessionHandle`, `NoiseSessionHandle`) with a production `UniFFISaqrCryptoProvider` delegating directly to `uniffi.tamma_saqr_ffi.*`.
   - `domain/transport/RouteSelector.kt`: Preference-ordered route table (`Lan > Tailscale > Tunnel > Relay`), mDNS LAN endpoint injection, health & latency tracking, monotonic route generation fencing, exponential backoff with jitter, and terminal-error detection (`DEVICE.REVOKED`, `HOST_REVOKED`, `DEVICE.REPAIR_REQUIRED`, `PAIRING.HOST_BUNDLE_INVALID`, `HOST_KEY_MISMATCH`).
   - `domain/transport/CompanionTransport.kt`: Suspendable WebSocket abstraction (`SaqrWebSocket`, `SaqrWebSocketFactory`), serialized one-in-flight RPC channel, pairing orchestrator (`pair()` with op `0x01` -> bundle verification -> SAS -> op `0x02` -> approval polling on op `0x03`), persistent reconnect/fallback loop with `after_seq` cursor resume, offline queue draining (live over Noise or sealed offline over Relay for `orc.prompt`/`orc.steer`), and sequential `events.resume` live polling.
   - `domain/transport/DaemonProjections.kt`: Parsers mapping live daemon JSON results (`inbox.list`, `thread.list`, `thread.read`, `workflow.list`, `workflow.read`, `diff.read`, `quota.read`, `device.list`, `events.resume`) into the domain models (`DecisionCard`, `OrcThread`, `WorkflowSummary`, `TurnDiff`, `ProviderAccount`, `UsageKpis`, `ModelUsage`, `SpendEntry`, `PairedDevice`) with zero demo/mock data.

2. **JVM Tests (`:core:domain`)**:
   - `TransportStateMachineTest.kt`: Route selection, LAN -> Relay fallback, generation fencing, backoff progression, fatal error stop (revoked / key mismatch / repair required), mDNS endpoint integration.
   - `SaqrWireAndPairingTest.kt`: Op framing, 1 MiB limit, relay handle & pairing handle derivation, relay envelope wrap/unwrap, full pairing flow (op `0x01` -> pin verify -> SAS -> op `0x02` -> `PAIRING.PENDING` / `DEVICE.UNKNOWN` retry -> op `0x03` session grant) against a deterministic fake transport, plus host-key substitution failure and revocation rejection.
   - `ReconnectAndSyncTest.kt`: Reconnect with `after_seq` cursor resume, delta vs snapshot refresh triggers, offline queue replay preserving `commandId`, sealed offline holdable commands over relay, and daemon JSON projection parsing.

3. **Android Platform Adapters & UI (`:app`)**:
   - `platform/CompanionStorage.kt`: Wraps device key material (`SaqrSecretMaterial`), verified paired workstation config (host ID, verified bundle, route hints, relay handle), and `SaqrSyncCursor` at rest in `AndroidKeystoreVault` (AES-256-GCM).
   - `platform/OkHttpSaqrWebSocket.kt`: `SaqrWebSocketFactory` using OkHttp `WebSocket` with binary `ByteString` frames, text control channel, custom `DPoP` upgrade header, and 1 MiB bounds.
   - `platform/LanMdnsDiscovery.kt`: `NsdManager` browser for `_tamma-saqr._tcp.` resolving LAN `ws://<host>:<port>/saqr` hints without trusting identity before Noise IK verification.
   - `ui/pairing/QrScannerDialog.kt`: CameraX + ZXing QR scanner (with runtime `CAMERA` permission request and manual URI paste fallback).
   - Wire `CompanionViewModel` and all five screens (`InboxScreen`, `OrcScreen`, `WorkflowsScreen`, `QuotasScreen`, `SettingsScreen`) to real daemon data, live event refreshes, honest route indicator (`Offline` / `LAN` / `Tailscale` / `Tunnel` / `Relay` + latency + reconnect/revoked banner), real diff hunk loading via `diff.read`, real quota bars/spend in `QuotasScreen`, and full QR pairing + SAS display + desktop approval progress in `SettingsScreen`. Preserve all fold/unfold `ContinuityController` invariants.

4. **Release Signing, CI & Docs**:
   - `apps/android/app/build.gradle.kts`: Release signing config from environment variables (`ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`) when present.
   - `.github/workflows/mobile-android.yml`: Add `v*` tag trigger and a release job that builds native `jniLibs` via `scripts/build-jni-libs.sh --android`, builds signed AAB + APK when signing secrets exist (or unsigned APK on `v*` tags if secrets are absent), uploads the signed AAB to Google Play internal track ONLY when all five secrets (`ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`, `PLAY_SERVICE_ACCOUNT_JSON`) are present (otherwise skips with a clear notice), and attaches the release APK to GitHub Releases on `v*` tags.
   - `apps/android/README.md`: Document live transport, pairing, NsdManager discovery, and all required release/Play CI secrets.
