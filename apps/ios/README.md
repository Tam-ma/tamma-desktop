# Tamma iOS/iPadOS companion

This is the native Swift 6 / SwiftUI companion for TammaDesktop. It pairs with your workstation through Tamma Saqr: you scan a QR code, compare a 4-character SAS, and the desktop approves the phone. The app has five surfaces: Inbox, `orc` Threads, Workflows & diffs, Quotas & Cost, and Settings & Pairing. **It never exposes a terminal.**

```sh
swift build && swift test                       # macOS, no Rust toolchain needed
scripts/build-xcframework.sh                    # Rust core → Frameworks/TammaSaqrFFI.xcframework + bindings
xcodegen generate && open TammaCompanion.xcodeproj
scripts/check-uniffi-adapter.sh                 # type-check the UniFFI adapter (CI)
```

## Layout

| Path | Contents |
|---|---|
| `Sources/TammaCore` | Pure-Swift domain and state machines, tested by `swift test` |
| `Sources/TammaUI` | SwiftUI views, components, EN/AR strings and the Apple framework adapters |
| `Sources/TammaApp` | The `@main` entry |
| `Bindings/` | UniFFI output from `crates/tamma-saqr-ffi` (pinned by `cargo test -p tamma-saqr-ffi --test bindings`) and `UniFFISaqrBridge` |
| `Tests/TammaTests` | Swift Testing suites |
| `project.yml` | XcodeGen spec: the app plus the `TammaSaqrFFI` framework, with Live Activities, camera, microphone and speech usage strings, an App Group and a Keychain group |

## The two bridges

`SaqrBridge` is the seam between the app and the protocol core.

- **`UniFFISaqrBridge`** is the production bridge. It calls the Rust `tamma-saqr-ffi` crate for pairing, Noise IK sessions, XChaCha20-Poly1305 envelopes, DPoP, the offline queue and sync reconciliation.
- **`ReferenceSaqrBridge`** is a dependency-free Swift implementation of the stateless parts that need no AEAD: QR parsing, the SAS, the wake validator, the zero-PTY guard, the relay envelope framing and the sealed-envelope HKDF key schedule and AAD. It backs previews and CI.

Both bridges are pinned to [`packages/saqr-protocol/fixtures/saqr-vectors.v1.json`](../../packages/saqr-protocol/fixtures/saqr-vectors.v1.json) (`SaqrParityTests`). CryptoKit has no XChaCha20, so sealing and opening run only in Rust.

## Invariants under test

- **Adaptive layout.** Moving from compact iPhone to iPad, Stage Manager or a foldable split keeps the `orc` draft, the thread cursor, the diff page and scroll anchor, and the decision selection. All of this state lives in the models, not in the view tree.
- **Offline queue.** States run `queued-local → sending → delivered → acked | failed | superseded`. A newer item supersedes older unsent ones (latest-wins). The same `command_id` is idempotent. A crash mid-send restores the item to `queued-local`. An unsent item that ages out fails with `expired — not delivered`.
- **CAS conflicts.** If the desktop decides first, the queued verdict fails as a `conflict` and a banner reads "Already decided by desktop at HH:MM".
- **Push.** The payload is exactly `{ wakeCode }`. In APNs `userInfo`, the only extra key allowed is `aps: {"content-available": 1}`. The app derives notifications locally, after an E2EE sync.
- **Live Activities.** At most one update every 30 s per activity. Ends happen immediately. Always-escalate decisions and multi-decider votes get only an Open action.
- **Zero PTY.** `pty.*`, `terminal.*`, `shell.*` and `tty.*` are refused (`REMOTE.PTY_FORBIDDEN`) by the guard, the outbox and the queue. No surface, route or allowlisted method is terminal-shaped.

## Pair and reconnect

Open Settings & Pairing, scan the desktop invitation or paste its link, compare the four characters, confirm on the phone and approve on the desktop. The signed bundle pins the host Noise key. The first authenticated session grant unlocks persistence in the device-only Secure Enclave Keychain. Physical devices wrap keys with the Secure Enclave. Simulator builds use the device-only Keychain directly. The QR supplies the LAN and relay endpoints. Bonjour can locate the paired desktop at a new LAN address. Both use the binary protocol in docs/spec/MOBILE-TRANSPORT.md. While connected the phone subscribes from its last applied sequence and refreshes the screen data when authenticated event pages arrive. Revocation and policy changes are desktop operations.

## TestFlight

Dispatch **Mobile — iOS companion** on main. Configure the testflight environment with APPLE_TEAM_ID, APP_STORE_CONNECT_API_KEY_ID, APP_STORE_CONNECT_ISSUER_ID and APP_STORE_CONNECT_API_KEY_P8 (the complete multiline PEM). Set IOS_DISTRIBUTION_P12_BASE64 to the base64 Apple Distribution certificate and private key, IOS_DISTRIBUTION_P12_PASSWORD to its export password and IOS_APP_STORE_PROFILE_BASE64 to the base64 App Store provisioning profile for app.tamma.companion. Set IOS_ACTIVITY_PROFILE_BASE64 to the App Store profile for the Live Activity extension (app.tamma.companion.activity). The main app profile must include the configured app group and keychain entitlements. Incomplete credentials produce a skip notice. Signing and upload run on an ephemeral macOS runner.
