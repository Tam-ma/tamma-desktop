# Tamma Android companion

Native Android companion for a paired `tammad` host: **Kotlin + Jetpack Compose + Material 3 Adaptive**, with first-class **Jetpack WindowManager** foldable support. It shares the Saqr protocol with the iOS app through `crates/tamma-saqr-ffi` (UniFFI). Architecture: [Mobile remote & E2EE relay](../../docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md).

## Modules

| Module | What it is | Needs |
|---|---|---|
| `:core:domain` | Pure Kotlin/JVM. Foldable posture engine, fold/unfold continuity, the five companion view models and state machines, the 6-state offline queue, the zero-PTY contract, the content-free push evaluator, `SaqrBridge` and its byte-exact Kotlin reference | A JDK (17+) |
| `:app` | Compose UI, WindowManager adapter, Android Keystore vault, Glance widget, notification channels and Live Updates, Lawh Reading Room `WebView` | An Android SDK (API 36) |

`settings.gradle.kts` includes `:app` only when an SDK can be found (`ANDROID_HOME`, `ANDROID_SDK_ROOT` or `local.properties`). Pass `-PjvmOnly=true` to force a JVM-only build.

```sh
# Any machine with a JDK, no Android SDK needed:
./gradlew -PjvmOnly=true :core:domain:test        # or: gradle -PjvmOnly=true :core:domain:test

# With an Android SDK (what CI runs):
./gradlew :core:domain:test :app:compileDebugKotlin :app:testDebugUnitTest :app:assembleDebug
```

CI runs [`mobile-android.yml`](../../.github/workflows/mobile-android.yml), filtered to paths that affect this app.

## Foldable postures

`WindowInfoTracker.windowLayoutInfo(activity)` feeds `WindowPostureAdapter`. The adapter converts each `FoldingFeature` from pixels to dp, rounding the hinge edges outward. The domain then computes one of four layouts:

| Posture | When | Layout |
|---|---|---|
| `CompactSinglePane` | Cover screen or phone (< 600 dp) | Bottom navigation bar, one destination (the deepest selection) |
| `ExpandedDualPane` | Unfolded flat or tablet | Navigation rail plus `ListDetailPaneScaffold`; Quotas uses `SupportingPaneScaffold`. On dual-screen devices with a flat separating hinge, the split follows the hinge |
| `BookPosture` | `HALF_OPENED` with a `VERTICAL` hinge | `BookFoldScaffold`. `leftPaneWidthDp + hingeGutterDp + rightPaneWidthDp == windowWidthDp`. The gutter covers the hinge (at least 24 dp) and is empty, so no card, text or button crosses the fold. Under Arabic RTL, reading order is mirrored but the hinge stays in place |
| `TabletopPosture` | `HALF_OPENED` with a `HORIZONTAL` hinge | `TabletopFoldScaffold`. Above the hinge: thread, Lawh artifact, turn diff, usage charts. Below the hinge: composer, Autonomy Dial, quick-steer bar, decision actions |

**Continuity.** `MainActivity` handles `orientation|screenSize|screenLayout|smallestScreenSize|keyboard|keyboardHidden` itself, so folding never recreates the Activity. The session lives in the `ContinuityController`, held by the `ViewModel`, which no posture change touches. That covers the draft, the project/thread cursor, the diff scroll offset, the selected decision, the offline queue and the connection generation. Tests walk every ordered posture transition and check that the session is unchanged.

## Contracts enforced in `:core:domain`

- **Zero PTY.** No surface, route, command kind or tabletop slot refers to a terminal. A remote principal gets `REMOTE.PTY_FORBIDDEN` for every PTY operation, and `tamma://terminal` does not parse.
- **Content-free push.** Only an exact `{ wakeCode }` payload is accepted. Any other field is refused, and the notification text is always generic.
- **Saqr parity.** `KotlinSaqrReference` reproduces [`saqr-vectors.v1.json`](../../packages/saqr-protocol/fixtures/saqr-vectors.v1.json) byte for byte. That covers the SAS (`2SGQ`), fingerprints, the JWK thumbprint, envelope v1 framing, HKDF envelope keys, the sealed AAD, and the full XChaCha20-Poly1305 sealed frame (HChaCha20 on top of JCA `ChaCha20-Poly1305`).

## Status and next steps

- The UI currently runs against an in-process **demo host** (`DemoGateway`). It implements the same `CommandGateway` contract, so every receipt, queue and conflict path is real.
- The JNI binding for `crates/tamma-saqr-ffi` will implement `SaqrBridge`. The interface follows the UniFFI shapes: records as data classes, typed results, and `ByteArray` for byte strings.
- Versions are pinned to the newest Compose BOM (`2026.06.01`) and Material 3 Adaptive (`1.2.0`) releases that compile against API 36, which is preinstalled on GitHub's `ubuntu-latest` image. Compose 1.12+ and Adaptive 1.3 need compileSdk 37.x.
