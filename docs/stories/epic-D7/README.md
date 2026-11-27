# Epic D7: Mobile Remote Companion (iOS & Android) & Zero-Knowledge E2EE Relay

## Overview

Epic D7 makes TammaDesktop controllable from the user's pocket. The companion is
an **Expo React Native app** (iOS + Android) that talks to the *same* `tammad`
daemon the CLI and Desktop talk to — over one of three transports: **direct
LAN/mDNS**, **Tailscale**, or a **zero-knowledge E2EE relay** built on
Cloudflare Workers + per-host Durable Objects (SYSTEM-DESIGN ADR-D5; the Saqr
and T3 Connect synthesis). The relay forwards opaque ciphertext frames it can
never decrypt; the daemon's action governance (Autonomy Dial 70–100 +
always-escalate floor) applies to remote commands exactly as to local ones.

The UX authority is [docs/design/MOBILE-COMPANION-UX-DESIGN.md](../../design/MOBILE-COMPANION-UX-DESIGN.md);
the component contracts come from
[docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md](../../design/DESIGN-SYSTEM-AND-COMPONENTS.md)
(RN twins); journeys J-08..J-12 in
[docs/design/DESIGN-STORIES.md](../../design/DESIGN-STORIES.md) carry the UX
acceptance criteria.

```text
┌───────────────────────────┐
│  Expo Companion (iOS/And) │  per-device hardware-backed keypair (D7-1)
│  5 tabs + widgets + voice │  DPoP-signed, idempotent commands (command_id)
└──────┬──────────┬─────────┘
  Noise IK + XChaCha20-Poly1305 E2EE frames (D7-2) — same wire either path
       │          │
 LAN/mDNS   Tailscale          ┌──────────────────────────────┐
 (sub-10ms) (tailnet)          │ Cloudflare Workers + DO      │
       │          │            │ (D7-3)                       │
       └────┬─────┴───────────▶│ opaque frame forwarding,     │
            ▼                  │ WS hibernation, DO SQLite,   │
┌──────────────────────┐       │ offline holds (24h TTL),     │
│ tammad (Rust daemon) │◀──────│ content-free push triggers   │
│ device registry,     │       └──────────────────────────────┘
│ approval queue,      │
│ action governance    │  PTY writer lease (D7-6) + optional
│ = local policy       │  Argon2id/XChaCha20 backup (D7-6)
└──────────────────────┘
```

## Security principles (settled)

- **Zero knowledge at the relay.** The relay sees bounded opaque frames, timing,
  and connection metadata — never prompts, diffs, code, or credentials. Push
  payloads are generic triggers; content is derived on-device after E2EE sync.
  Audited by design review + automated packet inspection (D7-3).
- **Device keys are hardware-backed and per-device.** Ed25519 (sign/DPoP) +
  X25519 (Noise IK) keypairs live in the iOS Secure Enclave / Android Keystore;
  app reinstall = new keys = re-pair + re-approve (D7-1).
- **The host approves, the host revokes, immediately.** Pairing: 5-minute
  single-use QR token embedding the daemon's static fingerprint → 4-char SAS
  compared on both screens → explicit approval from the daemon's device
  approval queue. Revocation closes sockets and rejects reconnects at once
  (D7-1).
- **One command surface, idempotent.** Every remote mutation carries a
  client-generated `command_id` (UUIDv7) persisted in `command_receipts` —
  replays (offline queue, retries) execute at-most-once; races return the
  original receipt or an honest conflict (SYSTEM-DESIGN §5).
- **Remote cannot out-permission local.** The daemon's action catalog governs
  every command regardless of origin surface; mobile approvals ride the same
  DecisionCard/resume path as desktop (no bypass — the epic-39 "no backdoor"
  rule, mobile edition).
- **Honest delivery states.** The offline queue's six-state taxonomy
  (`queued-local → sending → delivered → acked | failed | superseded`) is a
  product contract, not an implementation detail (D7-5).

## Stories

| Story | Title | Priority | Status | Est. Effort |
|-------|-------|----------|--------|-------------|
| D7-1 | [QR + DPoP Device Pairing, Approval & Revocation](./story-D7-1/D7-1-qr-dpop-device-pairing-approval-and-revocation.md) | P0 | drafted | 6–8 days |
| D7-2 | [Direct LAN, Tailscale & Noise E2EE Transport](./story-D7-2/D7-2-direct-lan-tailscale-and-noise-e2ee-transport.md) | P0 | drafted | 6–8 days |
| D7-3 | [Cloudflare Workers/DO E2EE Relay & Offline Holding](./story-D7-3/D7-3-cloudflare-workers-do-e2ee-relay-and-offline-holding.md) | P0 | drafted | 7–9 days |
| D7-4 | [Expo Mobile Companion — Inbox, Workflows, Diffs & Cost](./story-D7-4/D7-4-expo-mobile-companion-inbox-workflows-diffs-and-cost.md) | P0 | drafted | 8–10 days |
| D7-5 | [Push, Live Activities, Voice & Offline Prompt Queue](./story-D7-5/D7-5-push-live-activities-voice-and-offline-prompt-queue.md) | P1 | drafted | 7–9 days |
| D7-6 | [Remote PTY Writer Lease & Optional E2EE Backup](./story-D7-6/D7-6-remote-pty-writer-lease-and-optional-e2ee-backup.md) | P1 | drafted | 5–7 days |

## Sequencing

- **D7-1 first** (pairing/keys/registry), then **D7-2** (direct transports +
  the Noise frame layer everything rides). D7-2's frame layer is also what
  D7-3's relay carries — D7-3 can start its Worker/DO side in parallel and
  integrate when D7-2's wire lands.
- **D7-4** starts on the direct transports (LAN-first development) and grows
  relay + offline as D7-3/D7-5 land; it consumes the RN twins from D6-3/D6-4.
- **D7-5** depends on D7-3's content-free trigger path (APNs/FCM wake-ups) and
  D7-4's shell; **D7-6** last (lease mechanics over the settled transport +
  PTY seams from D2).

## Dependencies

- **D2 (daemon foundation)**: IPC/RPC router, `command_receipts` idempotency,
  `paired_devices` + device approval registry (projection), PTY supervisor +
  single-writer lease, seq-cursor replay/snapshot model.
- **D3/D4 (providers/workflows)**: quota projections + failover events (Cost
  widgets), `tasks_inbox` + decision respond path (Inbox decision cards),
  workflow summaries + document lineage reads (Workflows/diff surfaces), the
  autonomy policy command (mobile dial).
- **D6 (design stories)**: RN component twins (DecisionCard, QuotaBar,
  FailoverNotice, BudgetRing, ProviderAccountChip), the a11y contracts
  (44 px audit, announcement coverage extension), and the mobile UX spec's
  contracts (honest states, deep links, queue taxonomy).
- **External**: Apple developer program (APNs, Live Activities, App Intents),
  Firebase (FCM), Cloudflare account (Workers + DO, WebSocket Hibernation),
  Tailscale local API availability.
- **Design corpus**: MOBILE-COMPANION-UX-DESIGN (authoritative for every
  surface), DESIGN-SYSTEM (twins), DESIGN-STORIES (J-08..J-12, gates).

## Out of scope

- Desktop surfaces for pairing beyond the approval queue and QR display
  (Settings panel — D5 shell + D7-1's modal contract).
- Multi-host: v1 pairs phones to ONE daemon; multi-host switching is future
  (the device registry schema accommodates it).
- Relay-side anything-that-decrypts (by definition — and audited against).
- Translating the full desktop inspector (Device tab, preview) to mobile.
