# Implementation Plan — Story D7-1: QR + DPoP Device Pairing, Approval & Revocation

## Scope & Deliverable

When this story is done, the pairing lifecycle is real end-to-end: the daemon
mints **single-use 5-minute QR pairing tokens** (fingerprint + nonce + endpoint
hints) and renders them in the desktop Settings panel; the mobile side (RN
pairing flow module, run in an Expo dev harness until D7-4's shell lands)
generates **hardware-backed Ed25519/X25519 keypairs**, completes the encrypted
pairing transcript, and displays the **4-char SAS** beside the desktop's (with
keypad entry); the daemon's **approval queue** holds explicit approve/reject;
approved devices land in the `paired_devices` registry with live state in the
desktop device list; every authenticated request is **DPoP-bound** (validated
freshness + nonce cache); **revocation** closes sockets ≤ 2 s, rejects
reconnects, clears caches, and renders the honest revoked state on the phone.
The full lifecycle is DCB-audited. The shared crypto primitives (Ed25519/
X25519, Noise IK constants, DPoP) land in the `tamma-crypto` crate with this
story as first consumer (lockstepped with D7-2).

## Pre-Reading

- `docs/stories/epic-D7/story-D7-1/D7-1-qr-dpop-device-pairing-approval-and-revocation.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §2 (authoritative flow + rules)
- `docs/design/DESIGN-STORIES.md` J-08, P-07 prototype, §6 gates
- `docs/architecture/SYSTEM-DESIGN.md` §1 (E2EE Remote Gateway), §2 ADR-D5
  (Saqr + T3 Connect synthesis), §6.3 (pairing security model), §5 (frames +
  idempotency)
- `docs/spec/PRODUCT-SPEC.md` §3.4 (companion capabilities), §5 (reconnect
  budgets)
- T3 Connect's DPoP device-key pinning + host approval model and Saqr's
  XChaCha20/Argon2id posture (the named inspirations — read as design
  references, not code)
- Sibling plans: D2 (daemon registry/socket lifecycle + `tamma-crypto` crate
  ownership), D7-2 (Noise IK session key schedule — the post-pairing shape;
  constants agreed here), D7-3 (relay URL hint + pairing continuation), D7-4
  (mobile shell hosting), D5 (Settings panel)

## Design Decisions

- **D1 — One QR payload, no secrets.** The QR encodes
  `{v, hostFingerprintEd, hostFingerprintX, pairingNonce, endpoints:
  [mdns?, tailscale?, relay?]}` (compact JSON → QR). The pairing *secret* is
  nothing; trust flows from fingerprint comparison + the encrypted transcript
  + SAS + host approval. Endpoint hints are advisory (the phone tries in
  preference order; D7-2 owns the trying).
- **D2 — Transcript + SAS.** The pairing exchange is a fixed transcript:
  phone → `{deviceIdDoc, clientRandom}` encrypted under a key derived from
  X25519(phone, hostStaticX) + pairingNonce; host → `{serverRandom,
  approvalChallenge}`; SAS = 4 chars from `BLAKE3(transcript) mod charset^4`
  over the full ordered transcript on both ends. Mismatch anywhere = typed
  failure, zero persisted state (AC3's no-partial-state rule).
- **D3 — The approval decision is the daemon's, over its local UI only.**
  The join request sits in the daemon's approval registry (D2 projection);
  approve/reject are daemon commands invocable from the desktop Settings
  panel — not over the remote channel, so an unapproved device can never
  self-approve. Pending requests expire with the token TTL (timer task).
- **D4 — DPoP per request, in-memory nonce cache.** Proof =
  `Ed25519(deviceKey, "dpop" || method || path || bodyHash || nonce ||
  unixTime)`, 30 s timestamp window (±), per-device LRU nonce cache (1k)
  in daemon memory; replays and stale proofs get typed errors
  (`DPoP_REPLAY`, `DPoP_STALE`). Post-restart, the timestamp window holds
  (the cache is an optimization, not the boundary).
- **D5 — Session handoff to D7-2.** On approval the daemon derives the
  session's Noise IK static → the transport key schedule D7-2 owns; the
  interface between stories is `SessionKeyMaterial {deviceId, transportKeys,
  firstSeq}` produced here, consumed there (constants live in
  `tamma-crypto`).
- **D6 — Registry rows are projection, keys are never rows.** `paired_devices`
  stores public keys + label + state + last-seq (public data only); private
  material exists only in Secure Enclave/Keystore (phone) and daemon memory.
  `revokedAt` is a column, history is never deleted (AC7/9).
- **D7 — Mobile flow module decoupled from the app shell.**
  `apps/mobile/src/features/pairing/` is self-contained (navigation-free
  flow screens + view model) so it runs in the Expo dev harness now and D7-4
  mounts it unchanged.

## Implementation Steps

1. **CREATE `crates/tamma-crypto/src/pairing.rs` + `dpop.rs`** (crate owned
   with D2; this story lands these modules): transcript types, SAS derivation
   (BLAKE3 → 4-char), DPoP construction/validation, nonce cache; unit tests
   are the TDD core (below).
2. **CREATE `crates/tammad/src/remote/pairing_manager.rs`** — token minting
   (TTL + single-use registry in memory), transcript handling (D2), approval
   queue (registry commands + expiry timer), session material production
   (D5), revocation (socket close via the transport supervisor seam, cache
   clears, `DEVICE.REVOKED`).
3. **CREATE `apps/desktop/src/features/devices/PairingPanel.tsx`** — QR card
   (countdown, regenerate, expiry states), approval queue cards (label/SAS/
   fingerprint prefix + approve/reject), device list (live transport +
   last-seen, revoke with confirm); hosted in Settings (D5 seam); a11y +
   strings per the gates.
4. **CREATE `packages/contracts/src/rpc/pairing.ts`** —
   `PairingQrPayload`, `PairingTranscriptFrame`s, `DeviceRecord`,
   `ApprovalQueueItem`, `DpopError` codes; Zod + generated types shared with
   RN.
5. **CREATE `apps/mobile/src/features/pairing/`** — `ScanScreen` (camera →
   payload parse + fingerprint pin-on-first-use), `TranscriptRunner` (D2
   exchange over the reachable endpoint, dev-harness loopback), `SasScreen`
   (display + entry), `WaitingApprovalScreen` (honest waiting + reject
   notice), `PairedScreen`/`RevokedScreen`; hardware key module
   (`react-native-secure-storage`/Expo SecureStore + platform keystore
   attestation where available).
6. **CREATE `apps/mobile/src/features/pairing/pairing.test.env.ts`** — the
   Expo dev harness route mounting the flow for development + the E2E tests
   below (absorbed by D7-4 later).
7. **WIRE desktop IPC commands** — `pairing.token.mint`, `pairing.approve`,
   `pairing.reject`, `devices.list`, `devices.revoke` (all DPoP-free local
   commands behind the desktop session; remote-visible surface stays
   read-only via projections).
8. **CREATE tests + P-07 walkthrough note** (`story-D7-1/design-review.md`).

## Data & Schemas

- **SQLite (D2 migration, this story's contract):** `paired_devices
  {device_id UUID, label TEXT, platform TEXT, pubkey_ed TEXT, pubkey_x TEXT,
  granted_at INTEGER, revoked_at INTEGER NULL, last_seen_seq INTEGER,
  last_transport TEXT}` — public data only. `command_receipts` rows for
   approve/reject/revoke commands. In-memory only: token registry, transcript
   state, DPoP nonce caches, session key material.
- **Wire schemas:** step 4; QR payload ≤ ~512 bytes (QR-friendly);
  transcript frames ≤ 1 KiB, bounded, versioned `v`.
- **Phone-local:** device keypair (Secure Enclave/Keystore) + the host
  fingerprint pin (Expo SecureStore); nothing else persists pre-pairing.

## Events

- **Emits (daemon):** `DEVICE.PAIRING.REQUESTED` (device label + fingerprint
  prefixes + transport seen), `DEVICE.APPROVED` / `DEVICE.REJECTED`,
  `DEVICE.SESSION.STARTED` / `DEVICE.SESSION.ENDED` (transport tag),
  `DEVICE.REVOKED` (with `revokedAt`; immediate-termination metadata:
  sockets closed count). Tags: `deviceId`, `transport`. No key material in
  payloads (public fingerprints only, AC9/10).
- **Consumes:** transport state events (socket close verification), token
  registry expiry (internal timer → `DEVICE.PAIRING.REQUESTED` expiry
  follow-up event `DEVICE.PAIRING.EXPIRED`).

## TDD Test Plan

Rust (tokio tests in `tammad` + `tamma-crypto`) for the security core; Vitest/
RTL + Jest (RN harness) for screens; contract tests on the wire fixtures.

- **`pairing_token_tests`** — TTL expiry (clock-skewed fixture) rejects;
  single-use: second presentation → typed error; regenerate mints fresh
  nonce (old token invalid immediately). **AC1.**
- **`sas_tests`** — both endpoints derive identical SAS over the happy
  transcript; tampered transcript (MITM fixture: mutated serverRandom) →
  divergent SAS → both sides report mismatch, zero persisted state
  (registry empty). **AC3.**
- **`dpop_tests`** — valid proof accepted; replayed proof → `DPoP_REPLAY`;
  stale (> 30 s) → `DPoP_STALE`; wrong-key proof → `DPoP_KEY`; nonce LRU
  eviction keeps distinct nonces accepted; post-restart replays rejected by
  the timestamp window. **AC5.**
- **`approval_queue_tests`** — no approval → no registry row, phone gets
  nothing but waiting; approve → row + `DEVICE.APPROVED` + session material
  produced; reject → typed verdict to phone; ≥ 3 concurrent requests
  independent; TTL expiry clears pending. **AC4.**
- **`revocation_tests`** — revoke while a (loopback) session streams:
  sockets closed ≤ 2 s (measured), reconnect attempt → typed
  `DEVICE_REVOKED`, DPoP cache cleared (old nonces rejected as unknown
  key), `DEVICE.REVOKED` appended with metadata. **AC7.**
- **`fresh_install_tests`** — new keypair (harness regenerate) + old record:
  old record decays (last-seen), new pairing requires full flow. **AC8.**
- **`pairing_audit_replay_tests`** — from the appended events alone,
  reconstruct requested → approved → session-started → revoked with device
  identity; planted secret scan: no private/pairing material in any event,
  log line, or SQLite row. **AC9/10.**
- **`PairingPanel.test.tsx`** — QR card states (live countdown, expired →
  regenerate), queue cards render label/SAS/fingerprint, approve/reject call
  the commands, device list live state, revoke confirm flow; a11y: keyboard
  operable, announced states, strings externalized. **AC11 (desktop half).**
- **`pairing-flow.harness.test.ts` (RN)** — the flow module against a
  scripted daemon (dev harness): happy path ≤ 60 s (mocked camera),
  mismatch, rejected, revoked-after-pair states; screens' honest waiting/
  error copy asserted. **AC11 (mobile half).**
- **`pairing.contract.test.ts`** — Zod round-trips; QR payload size bound;
  frame bounds; error code enumerations.

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 QR token contract | 1, 2 | `pairing_token_tests` |
| 2 hardware-backed keys | 5 | harness attestation assertions |
| 3 SAS verification | 1, 2, 5 | `sas_tests` (+ MITM fixture) |
| 4 explicit approval queue | 2, 3, 7 | `approval_queue_tests`, `PairingPanel.test.tsx` |
| 5 DPoP-bound requests | 1, 2 | `dpop_tests` |
| 6 registry + sessions + events | 2, 3 | `approval_queue_tests`, audit replay |
| 7 immediate revocation | 2, 3, 7 | `revocation_tests` |
| 8 fresh install = fresh identity | 5, 6 | `fresh_install_tests` |
| 9 audit trail | 2 | `pairing_audit_replay_tests` |
| 10 secret hygiene | 2, 5, 6 | planted-secret scans |
| 11 UX flow budget + a11y | 3, 5, 6 | `PairingPanel`, `pairing-flow.harness` |

## Risks & Mitigations

- **Noise IK session schedule is D7-2's (parallel).** Mitigation: D5's
  interface (`SessionKeyMaterial`) + constants in `tamma-crypto` agreed in
  both plans; the pairing flow tests run against a loopback stub transport
  until D7-2's real transport lands (harness by design).
- **Secure Enclave/Keystore variance on Android OEMs.** Mitigation:
  StrongBox-where-available with documented fallback to Keystore +
  attestation assertions where supported; the device identity doc records
  the hardware level (honest, inspectable in the device list).
- **QR expiry races (token expires mid-transcript).** Mitigation: the
  transcript checks token state at each step; expiry mid-flow = typed
  failure + regenerate on both ends (tested).
- **Revocation correctness across three transports.** Mitigation: the
  transport supervisor seam (D2) provides one `closeDevice(deviceId)` —
  D7-2/D7-3 each implement their half; this story's tests use the loopback
  transport + a fake supervisor for the timing gate, with transport-level
  revoke tests owned by D7-2/3 (lockstep noted in both plans).
- **Camera/QR scanning flakiness in CI.** Mitigation: the RN harness
  injects the payload (mocked camera) — scanning itself is a manual test
  checklist item.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | crypto + daemon pairing manager | 2.0 |
| 3–4 | desktop panel + wire contracts | 1.0 |
| 5–6 | mobile flow module + harness | 1.5 |
| 7–8 | IPC commands + suites + P-07 note | 1.5 |
| **Total** | | **6.0** (story estimate: 6–8 days) |
