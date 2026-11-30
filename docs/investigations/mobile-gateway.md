# Mobile gateway integration

Evidence at branch base e288c8a:

- crates/tammad/src/daemon.rs:309 constructs the Saqr host before ServerState becomes shared. Start transport supervision once state is shared at line 330 and cancel with daemon shutdown.
- crates/tammad/src/ipc/saqr.rs:176 lazily opens the identity. Keep opt-out identity-free. Replace the audit-only executor at line 114 with domain dispatch using daemon runtimes.
- crates/tamma-saqr/src/service.rs:441 is a privileged local method table. Expose four fixed binary operations rather than allowing network peers to supply dispatch names.
- crates/tamma-saqr/src/service.rs:628 generates invitations from route state. Advertise actual bound addresses and peer-verifiable relay routes. Lines 706, 1150 and 1289 already authenticate pairing, grants and records.
- crates/tamma-saqr/src/service.rs:1397 fences device generation and persists command receipts. Read-only event polling needs no receipt rows. Keep the writer lock through mutations.
- crates/tamma-saqr/src/keys.rs:43 creates opaque host IDs. packages/saqr-relay/src/worker.ts:70 requires self-certifying host routing. Preserve Noise identity and route to the signing JWK thumbprint.
- packages/saqr-relay/src/host-do.ts:301 fences host generations, line 372 admits provisional DPoP principals, line 694 handles allowlist and holding controls. Recover allowlist and pending intents from durable host state on reconnect.
- crates/tamma-saqr-ffi/src/pairing.rs:246 and session.rs:67 implement the phone-side crypto. envelope.rs and dpop.rs supply relay wrapping and ingress proofs. Transport needs no new FFI.
- crates/tammad/src/ipc/workflows.rs:51 and crates/tamma-threads/src/service.rs:265 provide domain methods. crates/tamma-store/src/store.rs:340 supplies bounded keyset event pages.

## Implementation evidence

- crates/tammad/src/ipc/gateway/mod.rs:93 exposes daemon-wide config through the existing catalog. The desktop uses config.set_local without repo_path. crates/tammad/src/ipc/threads.rs:88 wakes the supervisor after a successful config change.
- crates/tammad/src/ipc/gateway/mod.rs:187 binds the actual socket and publishes its port through QR and mDNS. Line 216 bounds upgrades, binary frames and concurrent clients. One physical connection owns its session.
- crates/tammad/src/ipc/gateway/relay.rs:41 checks the allocation hello, synchronizes the registry and live intents, monitors heartbeat and drains held frames. Line 186 checks both routing layers and sends an ack after durable ingest.
- crates/tamma-saqr/src/service.rs:479 reads only public relay control metadata from existing tables. Line 701 builds route-bearing invitations. Line 1478 seals subscription deltas under the current device generation.
- crates/tammad/src/ipc/saqr.rs:115 maps remote aliases to daemon handlers. crates/tamma-threads/src/tree.rs:778 records remote thread-operation receipts in the mutation transaction. The companion event channel sends bounded sequence/type invalidations and rehydrates through screen RPCs.
- crates/tammad/tests/saqr.rs:436 exercises on-wire LAN pairing, approval, authenticated RPC, pushed events and live disable. The fake relay verifies DPoP and allocation reconnect, then delivers a sealed command twice and checks both acknowledgments and encrypted receipts.
