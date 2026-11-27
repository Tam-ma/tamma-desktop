# Story D4-6: Scheduled Workflows, Cron & Local Triggers

Status: drafted

## User Story

As a **developer automating recurring repository work**,
I want local cron schedules, file/Git hooks, and optional relay-held webhook triggers with pause/resume/run-now and an at-most-once SQLite ledger,
So that `tammad` can start durable workflows when I am away without duplicate runs after restart, retry storms, or false claims that a crashed invocation completed.

## Priority

P1 — Scheduling extends the core ADL catalog after durable workflows and governance exist. It is essential automation, but it must reuse—not shortcut—the established execution and decision paths.

## Scope

- Implement versioned cron schedule definitions, timezone/DST handling, overlap/misfire policy, a single scheduler actor, and a unique occurrence ledger.
- Implement project-scoped file watchers and Git event hooks with validation, debounce/coalescing and source-event deduplication.
- Integrate optional E2EE relay-held webhooks with offline fetch, provider authentication and replay protection.
- Implement pause/resume/run-now, honest missed/unknown states, governance checks, status/history and CLI/Desktop contracts.

Out of scope: exactly-once distributed execution claims, a second workflow engine, arbitrary shell hook execution, cloud multi-tenant scheduling, and relay/mobile cryptographic internals owned by D7.

## Acceptance Criteria

1. **Cron definitions are durable and deterministic.** A schedule stores schedule ID/version, project, ADL definition/version, validated input template, cron expression, named timezone, enabled state, overlap policy and misfire policy. The daemon computes and displays next/last occurrence using an injectable clock; invalid expressions/timezones/templates and unsupported definitions fail before activation.
2. **The ledger guarantees at-most-once scheduled invocation.** Each `(schedule_id, scheduled_for)` occurrence is claimed in one SQLite transaction before workflow dispatch, with a unique occurrence ID/idempotency key. Retry, concurrent scheduler ticks, daemon restart or duplicate delivery cannot create a second workflow for that occurrence. Crash after claim but before a known workflow start becomes `unknown`/missed and requires explicit run-now or reconciliation; it is not silently relabeled completed or automatically fired again.
3. **Restart and misfire behavior are bounded and visible.** Pause stops new claims without cancelling an already running workflow. Resume recomputes future occurrences and applies the declared policy: skip missed, run at most one latest catch-up, or another explicitly supported bounded option. DST-nonexistent times are skipped and ambiguous times follow a documented deterministic rule; restart cannot produce a catch-up storm.
4. **File triggers are scoped and coalesced.** Users can register project-owned include/exclude globs and event kinds. The watcher canonicalizes paths, prevents symlink/root escape and ignored/secrets-path triggers unless explicitly allowed, debounces bursts, coalesces changes by source key, and records a bounded path manifest/hash. File content and paths from an event cannot become arbitrary shell commands or workflow definitions.
5. **Git triggers are repository-validated and deduplicated.** Supported commit/head/tag/branch events resolve through the daemon Git registry to a canonical repo + commit + ref + event-kind source ID. Hook installation is explicit and non-destructive, asynchronous processing does not block normal Git commands, duplicates/force-updated refs follow documented identity rules, and every triggered workflow pins its intended repository revision.
6. **Relay-held webhooks remain optional, encrypted and replay-safe.** When enabled, D7's relay holds generic encrypted triggers while the daemon is offline; on reconnect the daemon fetches, decrypts and authenticates them, verifies the provider signature/timestamp through keychain-backed secrets, deduplicates provider event IDs, and records honest held/expired/invalid states. The relay never receives plaintext prompts, code, diffs or credentials and cannot directly invoke local RPCs.
7. **Run-now and overlap controls are explicit.** Run-now creates a distinct manual occurrence with its own command ID and validated current inputs; it does not rewrite or retry a previously claimed cron occurrence. Per schedule, overlap behavior is `skip`, `queue_one`, or explicitly permitted parallel execution where the target workflow supports it; queue depth is bounded and no default permits unbounded concurrent worktrees/providers.
8. **Triggers use canonical workflow and governance services.** Starting, pausing, stopping, decisions, provider quota/budget checks and every effect go through D4-3/D4-5 with the occurrence ID as correlation. A mandatory human decision leaves the workflow waiting; a disabled/denied background action is audited rather than reported as successful. Trigger payload text is untrusted workflow input, not elevated user policy intent.
9. **Operators can inspect and control every source.** Status/history APIs and CLI/Desktop views show enabled/paused state, schedule/source version, next run, last claim/start/completion, active workflow, queued/missed/unknown/failed counts, last error and relay holding state. Pause/resume/run-now/delete changes are receipted and audited; deleting a definition does not delete historical workflows/events.
10. **Fake-clock and real crash/integration tests pass.** Tests cover concurrent ticks, restart at every claim/start boundary, DST/misfire, file burst/path escape, Git duplicate/ref updates, webhook offline/replay/tamper/expiry, run-now races, pause/resume, quota/governance denial and long soak. macOS, Windows and Linux scheduling/filesystem/Git legs pass without Docker; relay cases use controlled E2EE test infrastructure.

## Dependencies

- **Prerequisite:** D2 sole-writer store/ledger/events/process supervision; D4-3 resumable ADL catalog; D4-5 background/effect governance; D3 provider budget/quota gates.
- **Optional integration:** D7 E2EE relay-held trigger fetch/decrypt/device/channel authentication.
- **Consumers:** CLI/Desktop schedule settings/status and Mobile remote status/control through canonical RPCs.

## Estimated Effort

5–7 days

## Dev Notes

- At-most-once is a deliberate reliability choice: a claimed occurrence may need manual reconciliation after a crash, but the scheduler never risks a duplicate autonomous effect by blindly refiring it.
- The occurrence claim and workflow start cannot be one distributed transaction. Store the occurrence ID as the workflow idempotency/correlation key and implement `claimed → started` reconciliation before declaring unknown.
- A fake clock is mandatory for deterministic cron/DST/misfire tests. Avoid sleeps-based tests for scheduler correctness.
- File/Git/webhook triggers all normalize into the same occurrence command path. Do not implement separate direct workflow-start logic per source.
- Run-now is new intent, not a mechanism to evade an existing unknown occurrence or its audit history.
