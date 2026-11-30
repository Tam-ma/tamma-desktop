# iOS transport investigation

The existing app constructs its store at apps/ios/Sources/TammaApp/TammaApp.swift:13. No transport drives it. SettingsView.swift:75 has a scan label, and PairingController.swift:28 parses an invitation without opening a socket. CommandOutbox.swift:48 records live methods locally. RouteManager.swift:16 expects successful authentication before marking a route healthy.

The QR and SAS UX follows docs/design/MOBILE-COMPANION-UX-DESIGN.md:41. D7-1 requires both SAS confirmation and host approval. D7-2 requires cursor resume and D7-4 requires host-authoritative rows. The phone-side pairing exchange lives at crates/tamma-saqr/src/client.rs:108, session open at line 160 and authenticated replies at line 310. The generated Swift binding exposes provisional pairing at apps/ios/Bindings/tamma_saqr_ffi.swift:1382 and the Rust session constructor at line 857 under the name SaqrNoiseSession.

## Implementation plan

Use the gateway contract for HTTP and WebSocket framing, authenticate each route with a fresh Noise session and update route health after finish. Keep the pending key material in memory until a desktop-approved authenticated session succeeds. Reuse SecureEnclaveKeyStore and feed decoded responses into the existing models. Test the transport with deterministic fakes, then compile the production framework and simulator application. Gate release signing on complete credentials.

## Wire and domain findings

The simulator app links the same TammaCore product from SwiftUI and the FFI framework. The app uses the generated SaqrNoiseSession API. The gateway returns task.inbox, thread.get, workflow.status and provider budget results in their daemon shapes. Thread detail includes message delivery state and typed output summaries. Some hosts omit message text and usage totals, which the UI labels accordingly.

The contract now includes encrypted push pages. Send subscribe=true on events.resume, open op 05 with the same Noise reader as op 04, and apply the new watermark after refreshing the projections. The relay handle and logical Noise host ID are distinct. Queue persistence is per approved device, and an interrupted send retains its UUIDv7.
