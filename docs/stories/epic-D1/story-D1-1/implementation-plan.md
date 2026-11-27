# Implementation Plan — Story D1-1: CLI Package Extraction & Daemon Auto-Bootstrap

## Scope & Deliverable

Deliver a buildable `apps/cli` package whose `tamma` binary is a thin, reconnectable client of `tammad`, plus reusable connection/bootstrap code and migrated characterization tests. The deliverable includes canonical state-root resolution, cross-platform endpoint selection, same-version daemon spawning under an advisory lock, protocol negotiation, redacted error mapping, config-overlay forwarding, idempotent RPC envelopes, and cursor-based subscriptions. It does not implement command-specific TUI behavior beyond a functional connection/status smoke path and does not change companion-repository worker packaging.

## Pre-Reading

- `docs/stories/epic-D1/story-D1-1/D1-1-cli-package-extraction-and-daemon-auto-bootstrap.md` — source of acceptance criteria.
- `docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md` — process topology, config contract, framing, and exit codes.
- `docs/architecture/SYSTEM-DESIGN.md` — ADR-D2/D3, state-root layout, IPC bounds, security, and crash recovery.
- `docs/spec/PRODUCT-SPEC.md` — CLI parity and performance requirements.
- Companion repo `Tamma/packages/cli/src/index.tsx`, `config.ts`, `state.ts`, `error-handler.ts`, `update-check.ts`, and package/build configuration — behavior to characterize before migration.
- Companion repo `Tamma/packages/cli/src/config.test.ts`, `config-layered.test.ts`, and `cli.integration.test.ts` — existing fixtures and process-level assertions.
- Epic D2 contracts for daemon health, endpoint metadata, migrations, and TS-bridge supervision.

## Design Decisions

- **D1 — Keep Commander + Ink at the edge, move effects behind a client interface.** The visual/command structure remains recognizable, while command handlers receive `DaemonClient` rather than engine/provider constructors. This makes parity tests able to use an in-memory fake without mocking transport details.
- **D2 — One canonical `TammaHome` value is constructed before any config or connection work.** It contains normalized root and derived paths. On Windows it also produces the SID-specific pipe name through native daemon/client helpers. Relative overrides, symlink escapes where prohibited, and non-user-owned state roots fail closed.
- **D3 — Bootstrap is compare-and-recheck under an OS lock.** Connect first; lock second; connect again; only then spawn. PID files are informational. The advisory lock and successful handshake are authoritative.
- **D4 — The installed CLI and daemon must share a protocol-compatible version lease.** Spawn an installation-manifest path, never an arbitrary shell command or the first `tammad` found on `PATH`. Development overrides are explicit and non-production.
- **D5 — The daemon owns full config resolution.** The CLI passes repository root, explicit config path, and scalar flag overlays. Native and legacy file/env layers resolve once in the daemon/bridge adapter; clients receive redacted values plus source tags. Legacy pure merge helpers may remain in the CLI only for golden comparison tests, not as a second production resolver.
- **D6 — Connection and operation cancellation are separate.** Aborting a command closes its streams and stops bootstrap waiting; it does not send workflow stop. Explicit `workflow.stop` is a later command.
- **D7 — All mutation retries reuse one command ID.** IDs are created before the first send and retained across reconnect within the operation. A new user invocation creates a new ID.
- **D8 — Initial sync is snapshot-or-replay, never guessed.** Subscribe from `after_seq`; `replay_too_old` triggers `snapshot` and a new cursor. Payloads above frame limits become blob descriptors.

## Implementation Steps

1. **Create the workspace package and migrate the baseline.** Add `apps/cli` with the existing Commander/Ink entry layout, executable mapping, version injection, TypeScript settings, and relevant Vitest tests. Use dependency versions already selected by the TammaDesktop workspace; do not introduce an unapproved framework. Verify the legacy help/version smoke before changing behavior.
2. **Port config characterization tests.** Copy representative default/user/repo/env/flag, explicit path, legacy fallback, malformed input, auth-mode, `<ENV_VAR>_FILE`, and optional-field fixtures. Mark assertions that must remain byte-compatible and separate SaaS-only command cases from local CLI expectations.
3. **Implement `TammaHome`.** Resolve `TAMMA_HOME` or the OS home directory, reject empty/relative/invalid values, create required directories with user-only permissions, and expose derived paths. Keep repo config discovery as a separate function so the two `.tamma` concepts cannot be conflated.
4. **Implement endpoint discovery and native identity.** Select `daemon.sock` on Unix and the user-SID pipe on Windows. Validate peer credentials/user ownership where supported, socket permissions, maximum endpoint lengths, and redacted display formatting.
5. **Build the framed JSON-RPC client.** Implement request IDs, command IDs, protocol `hello`, error taxonomy, cancellation, timeouts, 1 MiB frame ceiling, bounded buffers, and subscription messages. Add blob descriptor types without downloading unbounded data.
6. **Implement the bootstrap state machine.** Model `connecting → locked_recheck → spawning → awaiting_health → ready | failed`. Use direct detached spawn with sanitized stdio/env, an abortable 10-second default deadline, exponential backoff with jitter, and a final redacted diagnostic. Ensure concurrent waiters share the resulting endpoint rather than sharing an unsafe child handle.
7. **Implement stale metadata handling.** Under the lock, test liveness using the endpoint/handshake and native process information. Never signal a PID based solely on a file. Remove stale metadata only when the lock proves exclusive ownership and no live endpoint responds.
8. **Add protocol/version negotiation.** Compare supported protocol ranges and minimum daemon build. Return typed `upgrade_required`, `downgrade_blocked`, `migrating`, or `recovering` states; only `ready` permits mutations. Read-only health can explain degraded states.
9. **Add config overlay and redacted resolved-config DTOs.** Define `ConfigSource`, scalar CLI overlays, repo root, and explicit path. Implement secret-reference rendering and source provenance. Wire daemon responses into a compatibility adapter used by later legacy command handlers.
10. **Add resumable subscriptions and receipts.** Implement `after_seq`, 128-event replay handling, snapshot fallback, monotonic cursor assertions, and persisted `command_receipts` response handling. Retry only when the operation is idempotent or carries the same receipt ID.
11. **Wire process lifecycle and exit mapping.** Handle SIGINT/SIGTERM, broken pipes, reconnect waits, and explicit disconnect. Map usage/config/daemon failures to codes `2`, `3`, and `5`, and interruption to `130`; reserve other codes for the design contract.
12. **Run package and cross-platform verification.** Execute migrated CLI unit/integration tests, shared client-runtime tests, desktop workspace typecheck/lint/build, and native cold-start smoke tests on all three OS families. Inspect the final diff to confirm no SaaS runtime import or CLI SQLite writer remains.

## Data/Schemas

No independent CLI database is created. The story uses daemon-owned metadata and versioned contracts:

```text
TammaHome { root, databasePath, endpoint, lockPath, logPath, profilesPath,
            worktreesPath, blobsPath, scratchPath }

ClientHello { protocolMin, protocolMax, clientVersion, clientKind,
              clientInstanceId, processId }

DaemonHello { protocolVersion, daemonVersion, instanceId, state,
              currentSeq, migrations: { current, target } }

RpcRequest { jsonrpc: "2.0", id, method, params, command_id?: UUIDv7 }
RpcError { code, category, message, retryable, details?: redacted JSON }

ConfigSource = default | user | repo | env | flag | import
ResolvedConfigValue<T> { value: T | SecretRef, source: ConfigSource }
```

`daemon.pid` may contain daemon instance ID, PID, version, protocol range, and start time, but is not a correctness authority. `command_receipts` remains a daemon SQLite table; this story consumes its `original_result | conflict` responses.

## Events

The daemon emits audit/telemetry events for operations initiated through this client:

- `CLI.COMMAND.REQUESTED`, `.COMPLETED`, `.FAILED` — command name, receipt hash/ID, duration, exit category, no raw sensitive args.
- `DAEMON.BOOTSTRAP.REQUESTED`, `.STARTED`, `.READY`, `.FAILED` — lock wait and spawn diagnostics without environment values.
- `SESSION.CONNECTED`, `.DISCONNECTED`, `.RESYNC_REQUIRED` — client instance and sequence cursor.
- Existing config reload/migration events remain canonical; this story does not introduce duplicate `CONFIG.*` families.

Event emission must not turn an unsuccessful bootstrap into a database write when no database is ready. Pre-ready diagnostics go to the bounded daemon log; persistent events begin after store health.

## TDD Test Plan

Write tests before each implementation unit, using existing Vitest conventions in the migrated package and the native test conventions of Epic D2 for OS-specific helpers.

- **`tamma-home.test.ts`** — default/override derivation, relative and empty rejection, permission failures, repo config separation, and every derived path.
- **`config-parity.test.ts`** — run the legacy golden matrix against the daemon resolver adapter; cover order, legacy fallback/warnings, explicit path, auth modes, empty-vs-absent, secret-file precedence, redaction, and provenance.
- **`rpc-client.test.ts`** — fragmented/coalesced frames, maximum-size acceptance and overflow rejection, malformed JSON, cancellation, timeout, typed errors, command ID stability across retry, and secret-free error serialization.
- **`cursor-sync.test.ts`** — replay from zero and nonzero cursors, duplicate/out-of-order rejection, 128-event cap, snapshot fallback, and blob descriptor handling.
- **`bootstrap.test.ts`** — initially running daemon, cold spawn, lock-wait recheck, abort during backoff, health deadline, protocol mismatch, child exit, stale file cleanup, and live-PID preservation. Use a fake daemon binary with controllable health behavior.
- **Native concurrency integration** — launch ten real CLI processes against a temporary `TAMMA_HOME`; assert one daemon instance, one lock owner, identical database identity, and all clients ready. Repeat on Unix socket and Windows named-pipe CI legs.
- **Security integration** — other-user socket/pipe access fails, no TCP listener appears, endpoint diagnostics redact user-specific secret-like values, and provider environment is not inherited wholesale.
- **Ownership source scan** — fail on `new TammaEngine`, direct SQLite write construction, or provider process spawning under `apps/cli`; allow transport-only health fixtures.
- **Process exit tests** — codes `0`, `2`, `3`, `5`, and `130`, stdout/stderr separation, and daemon/workflow survival after client SIGTERM.
- **Parity smoke** — `tamma --version`, root help, and the status connection path run from the built artifact, not merely from imported modules.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — package/executable migration | Steps 1–2 | Built-artifact help/version smoke + migrated Vitest suite |
| 2 — canonical state root | Step 3 | `tamma-home` unit and cross-process path tests |
| 3 — automatic bootstrap | Step 6 | Cold-start fake/real daemon integration |
| 4 — concurrent startup/stale locks | Steps 6–7 | Ten-process concurrency and stale/live metadata tests |
| 5 — secure local transport/protocol | Steps 4, 8 | OS ACL/peer tests, no-listener check, mismatch matrix |
| 6 — config precedence | Step 9 | Legacy golden fixture parity |
| 7 — safe diagnostics | Steps 6, 9, 11 | Redaction snapshot/fuzz tests and log inspection |
| 8 — daemon-only execution | Steps 1, 5 | Ownership source scan + process/database runtime assertions |
| 9 — idempotent reconnect/resync | Steps 5, 10 | Retry receipt and cursor/snapshot tests |
| 10 — exit/signal behavior | Step 11 | Built CLI process exit and daemon-survival tests |

## Risks & Mitigations

- **Moving the package breaks SaaS worker builds that still import it.** Mitigation: coordinate with Tamma Story 47-1; leave companion-repository removal outside this story and run a consumer inventory before deletion.
- **A race starts two daemons or removes live metadata.** Mitigation: lock-recheck state machine, no PID-only kill logic, and real multi-process tests on each OS.
- **The CLI and daemon resolve different config.** Mitigation: daemon-only production resolution with versioned overlay DTOs and golden parity fixtures.
- **Retry repeats a consequential command.** Mitigation: UUIDv7 command IDs before first send, persisted receipts, and conflict tests at the daemon boundary.
- **Endpoint or log data leaks secrets.** Mitigation: structured redaction before serialization, no env dump, no secret config values, and output fuzz tests.
- **Unix socket length or Windows ACL behavior differs in CI.** Mitigation: native endpoint helpers, short temporary roots, OS-specific integration legs, and explicit unsupported-environment errors.
- **Bootstrap hangs after cancellation.** Mitigation: abortable backoff/health waits, detached child ownership rules, and event-loop exit tests.
