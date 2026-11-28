# Story D7-6: Mobile Orchestrator (`orc`) Thread Control & Optional E2EE Backup

Status: drafted

> **Scope Revision (2026-11-28 — Owner Decision):** Remote PTY / raw shell terminal attach on mobile is **explicitly removed**. Like Claude Mobile / T3 Code Mobile — tailored to Tamma's architecture — the Mobile Companion talks directly to **Main Orchestrator (`orc`) threads** that launch, coordinate, and steer autonomous workflows and multi-provider sub-threads. Shell/PTY terminals remain strictly on Desktop & CLI (`D2-4`, `D5-5`). Filename kept stable for link continuity.

## User Story

As a **developer controlling TammaDesktop from my phone**,
I want **a first-class mobile conversation & supervision flow with my Main Orchestrator (`orc`) threads (launching workflows, steering active runs, inspecting launched sub-threads and typed documents, and switching model tiers/accounts) plus optional passphrase-encrypted backup/restore of local history if enabled**,
So that **I drive my entire autonomous workstation cleanly through `orc` from anywhere — with zero cramped phone shell terminals.**

## Priority

P1 — the emergency lever that completes the remote-control promise (the
"terminal-first power user" persona's mobile escape hatch; MOBILE §6.4) and
the Saqr-inspired zero-knowledge backup posture. Not blocking the companion's
core loops; blocking the full J-12 journey.

## Scope

**In scope:**

- **Remote PTY attach (read-only tail)**: streaming the PTY ring buffer
  (8 MiB cap, blob overflow per SYSTEM-DESIGN ADR-D2) to the phone; chunked
  frames over the E2EE transport; reattach with cursor resume.
- **Single-writer lease**: the daemon's PTY supervisor arbitrates exactly
  one writer per PTY (desktop terminal, CLI TUI attach, provider agent,
  or a remote device); lease acquisition/release/takeover semantics; the
  provider agent's write path pauses at its next write boundary on
  takeover (bounded pause, never killed); release/restore semantics.
- **Takeover handoff UX**: confirm sheet explaining the effect; lease
  state visible on the desktop terminal header ("held by iPhone") and on
  the mobile header; takeover/release audited events.
- **The mobile terminal surface**: compact xterm-class renderer (readable
  at phone width, landscape), input affordances, escape-key palette for
  phones (no physical Esc), honest detached/reconnecting states.
- **Optional E2EE history backup** (Saqr pattern): export a workflow's
  (or the session's) terminal history as a single file encrypted with
  Argon2id-derived key (passphrase KDF, memory-hard parameters) +
  XChaCha20-Poly1305 (per-file nonce, AEAD); restore on any machine by
  passphrase; the passphrase is never transmitted, stored, or logged —
  daemon-side encryption with a user-provided passphrase over an
  interactive prompt (desktop) or the phone's secure text field.

**Out of scope:**

- The PTY supervisor itself (D2's `tamma-pty` — this story adds the lease
  arbitration + remote streaming over its seams).
- Multi-session terminal tabs on mobile (v1: one PTY at a time).
- Backup cloud sync/storage (the user moves the file; we only encrypt/
  decrypt).
- Desktop terminal UX (D5/D6 — only the lease-indicator integration).

## Acceptance Criteria

1. **Read-only tail by default.** Attaching to any PTY from the phone
   streams output without a lease: chunked E2EE frames, cursor-resumable
   reattach, scrollback capped at the ring buffer (cap visible, blob
   overflow offered as "load earlier" pagination).
2. **Single-writer invariant.** The lease is exclusive: with a writer
   holding it, no other surface can write to that PTY — enforced
   daemon-side at the write path (structural: writes without a held lease
   are refused with a typed error), not by UI convention; a test drives
   simultaneous write attempts from desktop, CLI, and phone and asserts
   exactly one writer's bytes land, in order.
3. **Takeover semantics.** Requesting the lease while a provider agent
   holds it pauses the agent's writes at its next write boundary (bounded
   — no kill, no restart; the agent resumes on release); taking over from
   another interactive surface (desktop/CLI) prompts that surface with the
   takeover notice; the handoff is audited (`PTY.LEASE.TAKEOVER` with
   from/to).
4. **Lease visibility.** Every terminal surface (desktop tab, CLI attach,
   mobile terminal) renders the current holder ("held by claude_work" /
   "held by iPhone"); state changes announce on all attached surfaces.
5. **Release & disconnect.** Releasing (explicit or disconnect with a
   grace period, default 30 s) returns the lease; a killed app releases
   via the daemon's lease timeout; nothing deadlocks (timeout tests).
6. **Mobile terminal surface.** Phone-width-readable rendering with
   landscape support; an escape-key palette (Esc/Tab/Ctrl/arrows) for
   touch; input is only enabled while the lease is held (read-only
   otherwise, visibly); honest detached/reconnecting states with
   last-frame timestamps.
7. **Takeover confirm sheet.** The confirm copy states the effect (agent
   writes pause at the next boundary; lease released on disconnect or
   explicitly; the action is audited) before the request is sent — the
   friction is deliberate (MOBILE §6.4).
8. **Backup format.** The encrypted export is a versioned container:
   Argon2id (memory-hard, tuned parameters recorded in the header) key
   derivation from the passphrase, XChaCha20-Poly1305 AEAD per container,
   with a magic header + KDF parameters + a verification blob (wrong
   passphrase fails with a typed error, fast-failing after the first
   block); the plaintext (scrollback history) never touches disk, the
   relay, or any event.
9. **Backup/restore round-trip.** Export on machine A → restore on
   machine B with the passphrase → identical scrollback (byte-equal
   round-trip test); wrong passphrase → typed failure, no partial
   restore; corrupt container → typed failure with the failing offset
   hidden (no oracle).
10. **Passphrase hygiene.** The passphrase exists only in the interactive
    prompt's memory (and the phone's secure field); it never appears in
    process args, environment, logs, events, or the backup container
    (planted-token scans across all surfaces).
11. **Audit trail.** Lease lifecycle (acquired/released/taken-over/
    timed-out) and backup operations (encrypted/restored — metadata
    only: byte counts, no content) are DCB events reconstructable by
    replay.
12. **A11y & i18n.** The mobile terminal exposes a "recent output" SR
    digest (verbosity-aware, per the TerminalDrawer contract) and
    operable controls; the escape palette is keyboard/SR-navigable; all
    strings externalized.

## Dependencies

- **D2 / `tamma-pty`** — the PTY supervisor, ring buffer, blob overflow,
  the lease seam this story completes (lockstepped: the lease primitive
  may land here if D2's plan leaves it as a seam).
- **D7-2** — the E2EE transport + stream channel (`openStream`) the PTY
  chunks ride.
- **D7-1** — device identity (lease grants are device-scoped; revocation
  tears down leases and streams).
- **D7-4** — the app shell hosting the terminal surface + navigation.
- **tamma-crypto** — Argon2id + XChaCha20-Poly1305 primitives (shared with
  D7-1/D7-2's usage of XChaCha).
- **D5/D6-5** — the desktop terminal's lease-indicator integration
  (TerminalDrawer states).
- **Design corpus** — MOBILE-COMPANION-UX §6.4 (authoritative flow),
  DESIGN-SYSTEM §4.13 `TerminalDrawer` (states + SR digest), DESIGN-
  STORIES J-12, Saqr's Argon2id/XChaCha20 backup posture (design
  reference).

## Estimated Effort

5–7 days

## Dev Notes

- **The single-writer invariant is the story**: everything else is
  conveniences around it. Enforce at the daemon's PTY write path — every
  surface's writes route through one gate that checks the lease. No
  "best-effort" mode.
- Provider-agent pause semantics: the agent's driver write loop polls the
  lease before each write (bounded stall); the pause must never
  translate into a provider timeout — the driver surfaces "awaiting PTY
  lease" as its own state (D3 driver integration note, lockstep).
- Lease grants are device-scoped and revocation-aware: a revoked device's
  held lease is force-released by `closeDevice` (D7-1's seam) — the
  timeout is the backstop, revocation is immediate.
- Backup container versioning from day one (`v1` header) — a KDF or
  cipher change later must not brick old backups; record parameters in
  the header, not the code.
- Argon2id parameters: memory-hard defaults tuned for the target machines
  (documented in the header; 64 MiB-class m, t=3 baseline — adjustable
  via the header, not user-facing knobs).
- The wrong-passphrase fast-fail (verify a small header blob first)
  avoids a full-file KDF burn on typos — but the KDF cost is the
  security; don't skip it for the real decrypt.
- Mobile input: the escape palette exists because phones lack Esc/Tab —
  discoverable, one tap, never modal over the terminal.

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
