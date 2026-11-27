# Story D1-1: CLI Package Extraction & Daemon Auto-Bootstrap

Status: drafted

## User Story

As a **terminal-first developer migrating from Tamma to TammaDesktop**,
I want the existing `@tamma/cli` to live in `TammaDesktop/apps/cli` as a thin client that resolves the shared `~/.tamma` state root, auto-starts a compatible `tammad`, and preserves layered configuration,
So that my familiar `tamma` executable uses the same durable state and execution engine as Desktop without Docker, manual daemon setup, a second SQLite writer, or account/config drift.

## Priority

P0 — Every other CLI story depends on the extracted package and reliable local connection. Manual daemon startup, divergent state roots, or a CLI-owned engine would invalidate the product's single-daemon architecture.

## Scope

- Migrate the Commander + Ink package, build entry point, executable name, and relevant tests from `Tamma/packages/cli` into `TammaDesktop/apps/cli`.
- Introduce a shared daemon client using Unix domain sockets on macOS/Linux and a user-SID ACL named pipe on Windows.
- Implement safe cold start, concurrent bootstrap, stale-lock handling, protocol negotiation, bounded health waits, reconnect, and redacted diagnostics.
- Preserve legacy config precedence and fallback behavior while exposing native `config.toml` settings through one daemon-resolved view.
- Ensure only the daemon-supervised TS bridge may instantiate legacy TypeScript engines/providers.
- Establish versioned RPC envelopes, command IDs, sequence-cursor subscriptions, and bounded frames for later stories.

Out of scope: detailed TUI/service parity (D1-2), archive import (D1-3), new account/inbox commands (D1-4), Desktop control handoff (D1-5), and SaaS worker-runner changes in the companion repository.

## Acceptance Criteria

1. **Package and executable are migrated.** `apps/cli` builds a Node executable named `tamma`, injects the release version in the same manner as the legacy bundle, and retains the existing Commander/Ink module structure needed by D1-2. Migrated unit tests run without importing the SaaS repository at runtime.
2. **Canonical state root is shared.** With no override, client and daemon use `~/.tamma`; with `TAMMA_HOME`, both use the same normalized absolute directory. Repository `.tamma/config.json` remains a config layer, never a second global database. Tests prove database, socket/pipe metadata, logs, profiles, worktrees, blobs, and scratch paths derive from that root.
3. **A stopped daemon auto-starts.** A daemon-backed command with no listening endpoint acquires the bootstrap lock, starts the same-installation `tammad` directly without a shell, and waits no more than the configured bounded deadline for health and protocol success. The command then performs its requested RPC without a second manual step.
4. **Concurrent bootstrap converges.** At least ten simultaneous cold-start clients produce exactly one daemon process and one database writer. A client that waited for the lock rechecks the endpoint before spawning. Stale PID/socket metadata is removed only after lock/liveness validation; a live process is never killed by PID-file inference.
5. **Transport is local and authenticated by OS boundary.** macOS/Linux sockets have mode `0600`; Windows uses `\\.\pipe\tamma-<user-sid>` restricted to that user. No TCP listener is created by default. Handshakes reject unsupported protocol versions with a typed upgrade-required error and no state mutation.
6. **Layered configuration is preserved.** Golden fixtures verify `defaults → ~/.tamma/providers.json → repo .tamma/config.json → environment → CLI flags`, explicit `--config`, legacy `tamma.config.json` fallback/warnings, `<ENV_VAR>_FILE` secret handling, and approval/verbose flag overrides. `config.toml` adds native settings without changing the resolved legacy fixture results.
7. **Secrets and diagnostics are safe.** Resolved config and connection errors expose field provenance and redacted paths but never raw API keys, OAuth tokens, Git credentials, or pairing private keys. Bootstrap errors include the daemon log location and a retryable category.
8. **Execution ownership is daemon-only.** Source scans and runtime tests prove `apps/cli` does not instantiate `TammaEngine`, open a SQLite writer, start provider subprocesses, or create a standalone polling loop. Legacy engine imports, where still needed, occur behind the daemon-supervised lazy TS bridge.
9. **Reconnect cannot duplicate effects.** Every mutating RPC carries UUIDv7 `command_id`; a dropped response followed by retry returns the persisted original receipt. Sequence subscriptions use `after_seq`, replay at most 128 events, and fall back to a projected snapshot when the cursor has aged out.
10. **Failure and signal behavior is scriptable.** Bootstrap/health/protocol failures map to design-doc exit `5`; invalid state root/config maps to `3`; interruption maps to `130`. SIGINT/SIGTERM closes the client connection cleanly and does not kill an independently running daemon or unrelated workflow.

## Dependencies

- **Prerequisite:** Epic D2 supplies `tammad`, local socket/pipe server, SQLite WAL store, health/protocol handshake, sequence synchronization, and supervised TS bridge interfaces.
- **Prerequisite for provider execution:** Epic D3 supplies isolated `ProviderInstanceId` profiles and sanitized launch environments; D1-1 must not recreate them.
- **Source baseline:** `Tamma/packages/cli/src/index.tsx`, `config.ts`, `package.json`, and tests; Tamma Story 47-1 must decouple SaaS CI workers before the companion CLI is removed.
- **Feeds:** D1-2 through D1-5 and all Desktop/Mobile clients through shared contracts and client-runtime conventions.

## Estimated Effort

5–7 days

## Dev Notes

- Copy characterization tests before refactoring. Package extraction and daemon redirection in one untested rewrite would make parity failures difficult to localize.
- Keep transport and bootstrap in `packages/client-runtime` or a small reusable client package; keep Commander presentation in `apps/cli`.
- The daemon path comes from a signed version lease/install manifest, not `PATH` guessing. Development may use an explicit override covered by tests.
- Backoff sleeps must be abortable. Avoid a health poll that keeps the Node event loop alive after cancellation.
- Do not make the CLI a database reader for status; even read-only snapshots come from the daemon so migrations and recovery remain centralized.
- Preserve `exactOptionalPropertyTypes`-style config semantics when porting merge code: absent is different from explicitly empty.
