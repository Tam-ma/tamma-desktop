# Implementation Plan — Story D7-6: Remote PTY Writer Lease & Optional E2EE Backup

## Scope & Deliverable

When this story is done, the daemon arbitrates a **single-writer PTY lease**
per terminal (desktop tab / CLI attach / provider agent / remote device — one
gate at the write path, exclusive, lease-timeout and revocation-aware), the
phone gets the **remote terminal**: read-only tail by default (chunked E2EE
frames, cursor-resumable, ring-buffer cap with paginated blob overflow),
explicit **takeover** with a confirm sheet (agent writes pause at the next
boundary; handoff audited and visible on every surface), and a compact
xterm-class mobile renderer with the touch escape palette. The optional
**E2EE history backup** ships as a versioned Argon2id + XChaCha20-Poly1305
container (passphrase never leaves the prompt/secure field; round-trip
restore on any machine; wrong passphrase fast-fails with a typed error).

## Pre-Reading

- `docs/stories/epic-D7/story-D7-6/D7-6-remote-pty-writer-lease-and-optional-e2ee-backup.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §6.4 (authoritative flow)
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.13 `TerminalDrawer`
  (states, lease indicator, SR digest)
- `docs/design/DESIGN-STORIES.md` J-12, §6 gates
- `docs/architecture/SYSTEM-DESIGN.md` §1 (`tamma-pty`: 8 MiB ring,
  single-writer lease named), §2 ADR-D2 (blob hygiene), §5 (stream
  partitioning)
- Saqr's Argon2id/XChaCha20-Poly1305 backup/restore posture (design
  reference)
- Sibling plans: D2/`tamma-pty` (supervisor + lease seam), D7-2 (stream
  channel + transport), D7-1 (device scope + revocation seam), D7-4 (shell
  hosting), D3 (provider driver write-loop integration for pause
  semantics — lockstep), tamma-crypto crate plan

## Design Decisions

- **D1 — One write gate, every writer.** `PtyLeaseGuard` in `tamma-pty`
  wraps the supervisor's write path: every write (desktop IPC, CLI attach,
  provider driver, remote device) passes `guard.write(deviceId/session,
  bytes)`; no lease → typed `PTY_NOT_WRITER` refusal. The invariant is
  structural (AC2's simultaneous-writer test is the proof), UI convention
  is irrelevant.
- **D2 — Lease states are a small machine.** `free → held(holder,
  acquiredAt, heartbeat) → takeover-pending(newHolder, deadline) → held`.
  Heartbeat 5 s; timeout 30 s (config floor); revocation (`closeDevice`)
  force-releases immediately; CLI/desktop takeover from a remote holder
  prompts the holder with a notice, then a 10 s grace before force
  takeover (interactive-to-interactive only — never force a provider
  agent without its driver's cooperation).
- **D3 — Provider-agent pause is driver-level, bounded, visible.** The D3
  driver's write loop checks the lease before each write; on foreign hold
  it enters `awaiting-pty-lease` state (bounded stall, surfaced in
  workflow state — never a provider timeout, never a kill). Lockstep
  MODIFY in D3's plan; a stub driver (write loop with the check) carries
  the tests until it lands.
- **D4 — Remote stream = cursor + chunks.** The PTY stream reuses D7-2's
  `openStream` channel: frame = `{sessionSeq, chunk}`; reattach sends
  `attach(afterSessionSeq)` → replay from the ring buffer (≤ the 8 MiB
  window) or a "history paginated" pointer for older blob-backed
  scrollback (explicit "load earlier" only — never eager).
- **D5 — Mobile renderer is compact, not full.** A terminal text renderer
  tuned for phone width (no pixel-perfect VT; the honest trade-off is
  documented in the empty state) + the touch escape palette
  (Esc/Tab/Ctrl/arrows/F-keys) as a persistent accessory row. Input
  enabled only while the lease is held.
- **D6 — Backup container format (v1).**
  `TMMBAK1 || argon2id{m,t,p,salt} || verify-blob (16B AEAD of a fixed
  marker) || ciphertext (XChaCha20-Poly1305, per-container nonce)`.
  Wrong passphrase: KDF runs once, verify-blob fails → typed error
  (fast-fail without decrypting the body). Corrupt body: AEAD failure →
  typed error (no offset oracle). Parameters travel in the header; code
  reads them, users never tune them.
- **D7 — Passphrase handling.** Desktop: interactive prompt (TUI/desktop
  dialog — never argv/env); mobile: secure text field; the passphrase
  buffer is zeroized post-use (best-effort on both platforms,
  documented); planted-token scans assert absence from logs/events/
  args/containers.

## Implementation Steps

1. **CREATE `crates/tamma-pty/src/lease.rs`** — the `PtyLeaseGuard` (D1)
   + lease machine (D2): acquire/heartbeat/takeover/release/timeout/
   force-release hooks (revocation + disconnect grace); integrate at the
   supervisor's write path (MODIFY D2's seam per its plan).
2. **CREATE `crates/tamma-pty/src/stream_export.rs`** — chunked stream
   frames + cursor semantics (D4) over the ring buffer + blob pagination
   pointer; wire to the IPC router + D7-2's remote stream channel.
3. **CREATE the provider-driver pause integration** — stub driver with
   the lease check (D3) + lockstep note/MODIFY in D3's plan for the real
   drivers.
4. **CREATE `apps/mobile/src/features/terminal/RemoteTerminal.tsx`** —
   read-only tail view (renderer per D5), takeover confirm sheet (AC7's
   copy), lease-held input mode + escape palette, detached/reconnecting
   states with last-frame timestamps, "load earlier" pagination, the SR
   digest action (TerminalDrawer contract).
5. **MODIFY desktop TerminalDrawer (D5/D6 seam)** — render remote holders
   ("held by iPhone", amber) + takeover notices (D2's
   interactive-to-interactive prompt); CLI attach gets the same notice
   path via the TUI.
6. **CREATE `crates/tamma-crypto/src/backup.rs`** — the container format
   (D6): encrypt/decrypt + verify-blob + header parse; unit tests are the
   format's golden files (round-trip + tamper fixtures).
7. **CREATE the backup UX** — desktop: Settings/Terminal "Export
   encrypted history…" (passphrase prompt dialog) + "Restore…"; mobile:
   the same via secure field + file picker (the user moves the file);
   progress + typed errors; `BACKUP.ENCRYPTED/RESTORED` events (metadata
   only).
8. **CREATE tests** (below) + the J-12 walkthrough note
   (`story-D7-6/design-review.md`).

## Data & Schemas

- **Daemon (in-memory):** lease table per PTY session (holder, heartbeat,
  timeouts). **SQLite:** no new tables — stream chunks live in the ring
  buffer + blobs (existing); backup containers are files the user moves
  (default export dir: user-chosen via dialog; never auto-written).
- **Wire:** PTY stream frames `{sessionSeq, chunk: bytes}` (CBOR, ≤ 64 KiB
  per chunk, frame ceiling per D7-2); lease-state events to all attached
  surfaces.
- **Backup container:** as in D6 (versioned, self-describing).

## Events

- **Emits (daemon):** `PTY.LEASE.ACQUIRED {holder, kind}` /
  `PTY.LEASE.RELEASED {holder, reason}` / `PTY.LEASE.TAKEOVER {from, to}`
  / `PTY.LEASE.TIMEOUT {holder}` (lease audit trail), `PTY.STREAM.
  ATTACHED/DETACHED {deviceId}`, `BACKUP.ENCRYPTED {bytes, workflowId?}` /
  `BACKUP.RESTORED {bytes}` (metadata only — never content, AC11).
- **Consumed:** revocation events (force-release), transport state
  (detached rendering), D7-2 stream channel frames.

## TDD Test Plan

Rust tokio tests (lease + backup core); Jest/RTL + headless RN for the
terminal surface; an integration test with the loopback daemon + fake
drivers.

- **`lease_exclusivity_tests`** — simultaneous writers (desktop IPC +
  CLI + phone + stub driver): exactly one writer's bytes land, in order;
  non-holders get typed `PTY_NOT_WRITER`; takeover pauses the stub
  driver at its next write (bounded, state `awaiting-pty-lease`) and
  resumes on release. **AC2/3.**
- **`lease_lifecycle_tests`** — heartbeat timeout (30 s, fake clock);
  disconnect grace; revocation force-release (≤ 2 s, D7-1 seam);
  interactive-to-interactive takeover prompts + 10 s grace; no deadlock
  after holder death (timeout fires, lease returns to free). **AC3/5.**
- **`pty_stream_tests`** — chunked frames in order; reattach
  `afterSessionSeq` replay from the ring; overflow beyond 8 MiB →
  pagination pointer, "load earlier" honored; frame ceiling respected.
  **AC1.**
- **`backup_format_tests`** — round-trip byte-equal; wrong passphrase →
  typed error (fast-fail, KDF called once); tampered verify-blob and
  tampered body → typed errors (no offset leak); header parameter
  variance (older m/t) parses; golden container fixtures pinned.
  **AC8/9.**
- **`passphrase_hygiene_tests`** — planted marker scans: absent from
  argv/env (asserted via process snapshot fixture), logs, events, and
  the container; prompt buffers zeroized (allocation-scrub assertion
  where the platform allows). **AC10.**
- **`RemoteTerminal.test.tsx`** — read-only default (input disabled,
   visibly); takeover sheet copy; lease-held input + escape palette
   (Esc/Tab/Ctrl/arrows); detached/reconnecting states + last-frame
   timestamp; SR digest at three verbosity levels; landscape layout.
  **AC4/6/7/12.**
- **`DesktopLeaseIndicator.test.tsx`** — "held by iPhone" amber state +
  takeover notice path (D5 TerminalDrawer integration). **AC4.**
- **`pty_audit_replay_tests`** — lease lifecycle + backup metadata
  reconstructable from events alone; content never present (marker
  scans). **AC11.**
- **`remote-pty.e2e.ts` (headless RN + loopback daemon)** — J-12: tail →
  takeover (stub agent paused) → run a command → release → agent
  resumes; disconnect-mid-lease → timeout releases; backup export
  (loopback) → restore on a second "machine" (fresh harness) byte-equal.
  **Journey gate.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 read-only tail default | 2, 4 | `pty_stream_tests`, `RemoteTerminal.test.tsx` |
| 2 single-writer invariant | 1 | `lease_exclusivity_tests` |
| 3 takeover semantics | 1, 3 | `lease_exclusivity_tests` (pause/resume) |
| 4 lease visibility everywhere | 4, 5 | `RemoteTerminal/ DesktopLeaseIndicator` tests |
| 5 release, timeout, no deadlock | 1 | `lease_lifecycle_tests` |
| 6 mobile terminal surface | 4 | `RemoteTerminal.test.tsx` |
| 7 takeover confirm sheet | 4 | copy assertions + e2e |
| 8 backup format | 6 | `backup_format_tests` |
| 9 round-trip + typed failures | 6, 7 | `backup_format_tests` (round-trip), e2e |
| 10 passphrase hygiene | 7 | `passphrase_hygiene_tests` |
| 11 audit trail | 6, 7 | `pty_audit_replay_tests` |
| 12 a11y & i18n | 4 | SR digest levels, strings lint |

## Risks & Mitigations

- **Provider drivers without the lease check (D3 lag).** Mitigation: the
  stub driver proves the semantics; the write-gate refuses unleased
  writes regardless (the guard doesn't trust drivers — D3's integration
  makes the pause *graceful* rather than making the invariant possible).
- **Mobile VT fidelity gaps break real workflows (vim, full-screen TUIs).**
  Mitigation: honest scope (D5) — the empty state says "emergency lever,
  not a daily driver"; full VT parity is a documented non-goal with the
  escape palette carrying the common keys.
- **Lease timeouts vs long-lived remote sessions.** Mitigation: heartbeat
  (5 s) keeps live sessions alive; the 30 s timeout only reaps the dead;
  grace + takeover rules keep interactive surfaces polite (D2).
- **Argon2id parameter tuning vs low-power phones.** Mitigation:
  parameters in the header (D6) with mobile-baseline defaults; KDF runs
  once per operation (fast-fail design); a progress indicator for the
  deliberate cost.
- **Backup file handling across platforms (file pickers, app sandbox).**
  Mitigation: the user moves the file (share/save sheets); no cloud path
  to build or secure.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–3 | lease guard + stream export + driver pause stub | 1.5 |
| 4–5 | mobile terminal + desktop indicator | 1.5 |
| 6–7 | backup format + UX (both platforms) | 1.0 |
| 8 | suites + e2e + J-12 note | 1.0 |
| **Total** | | **5.0** (story estimate: 5–7 days) |
