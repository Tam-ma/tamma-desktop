# Implementation Plan — Story D4-6: Scheduled Workflows, Cron & Local Triggers

## Scope & Deliverable

Deliver the daemon scheduler actor, durable cron/source definitions and unique occurrence ledger, file/Git/webhook normalization, bounded misfire/overlap behavior, pause/resume/run-now, and status/history APIs. All sources converge on one idempotent D4-3 workflow-start command and D4-5 gate. The implementation explicitly provides at-most-once invocation and visible reconciliation/unknown states rather than claiming exactly-once execution.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-6/D4-6-scheduled-workflows-cron-and-local-triggers.md` — acceptance criteria and reliability semantics.
- D4-3 workflow start/idempotency/graph contracts and D4-5 background/effect governance.
- D2 SQLite transactions, command receipts, Git registry/worktrees, file/process supervision and DCB events.
- D3 quota/budget gates and D7 E2EE relay-held webhook contracts for optional integration.
- Companion repo Tamma scheduled-trigger/admin and webhook implementations/tests for behavior reference; local design replaces tenant runners with the single daemon actor.
- Workspace-approved cron/timezone/file-watcher libraries and platform filesystem/Git hook constraints confirmed in Cargo manifests before implementation.

## Design Decisions

- **D1 — One scheduler actor and one occurrence writer.** Ticks serialize through `tammad`; uniqueness in SQLite remains the final guard across crashes/concurrent commands. No Desktop/CLI process runs its own timer loop.
- **D2 — Claim before dispatch, reconcile by occurrence ID.** Insert `claimed` uniquely, then start workflow with occurrence ID as idempotency key, then mark started/completed/failed from workflow events. Restart reconciles known starts; an unresolvable claimed occurrence becomes unknown and is never auto-refired.
- **D3 — All trigger kinds normalize to `TriggerOccurrence`.** Cron uses scheduled instant; file/Git/webhook use source event ID plus observed instant. Unique source keys and the occurrence ledger feed one starter.
- **D4 — Bounded policies replace catch-up storms.** Supported misfire behavior is skip-all or catch-up-latest-one; overlap is skip, queue-one, or parallel only for explicitly compatible definitions. Defaults are conservative and queue/parallel limits are validated.
- **D5 — DST rules are explicit.** Named IANA timezone is stored. Nonexistent local times skip; ambiguous times use the first occurrence. `next_run` derives from the timezone library and injectable clock, not manual local-time arithmetic.
- **D6 — Local source payloads are data, not executable hooks.** File and Git integrations map validated fields into a closed workflow input schema. No hook shell command, arbitrary definition URL or environment override is accepted from an event.
- **D7 — Webhook relay is transport only.** D7 carries encrypted envelopes and holds them offline; the daemon performs decryption, provider signature/timestamp verification and event-ID replay checks before occurrence creation. Relay metadata is generic and non-authoritative.
- **D8 — Run-now has separate identity and fresh policy.** A manual occurrence references the schedule version but uses a manual command/occurrence ID and current validated inputs/policy. It cannot mark a failed/unknown scheduled occurrence as completed.

## Implementation Steps

1. **Define schedule/source/occurrence contracts.** Add cron/timezone/template validation, definition versions, source kinds, overlap/misfire policies, manual/scheduled identity, bounded inputs and status/history DTOs. Confirm chosen cron/timezone/file-watch dependencies against workspace manifests/defaults.
2. **Add migrations and transactional ledger.** Create schedule, trigger source, occurrence and relay replay tables with unique cron instant/source event/idempotency constraints, workflow reference, safe input hash/blob, timestamps and status transitions. Integrate command receipts.
3. **Implement cron computation and scheduler actor.** Use injectable clock, named timezone/DST rules, next-run projection, serialized ticks, leader/single-daemon assumptions, pause/resume and bounded catch-up/overlap handling. Persist scheduler checkpoints without running timers in clients.
4. **Implement occurrence start/reconciliation.** Claim in one transaction, invoke D4-3 with occurrence idempotency/correlation, record workflow ID/start, subscribe to completion/failure/decision state, and reconcile `claimed/unknown` after restart without duplicate dispatch.
5. **Implement pause/resume/run-now/admin RPCs.** Add receipted create/update/enable/pause/resume/delete/list/history/run-now; validate current definition/input/project/governance/quota; preserve historical occurrences/workflows after definition deletion and bound manual overlap/queue.
6. **Implement file triggers.** Register canonical project roots/globs/kinds, native watcher lifecycle, path/symlink/secret/ignored-file policy, burst debounce/coalescing, bounded manifests/hashes and source IDs. Normalize accepted events into occurrence claims and handle watcher degradation visibly.
7. **Implement Git triggers.** Add explicit non-destructive hook installation/registration where needed plus daemon Git polling/event ingestion, canonical repo/commit/ref/kind identity, asynchronous processing, revision pinning, ref-update/force-push semantics and duplicate suppression.
8. **Implement relay-held webhook ingestion.** Add optional D7 fetch/decrypt channel, provider event schema/signature/timestamp verification via keychain references, provider event replay table, offline held/expired/invalid status, bounded backlog and occurrence normalization. Keep relay unable to call workflow RPC directly.
9. **Apply governance and operational controls.** Check background action enablement and current dial/floors before dispatch/effects, surface pending decisions, enforce provider quota/budget, stop new claims on degraded policy, and preserve running workflow control through canonical APIs.
10. **Expose projections and diagnostics.** Publish schedule/source next/last/active/queued/missed/unknown/failed/relay fields, occurrence history pages, safe path/event manifests, receipts and structured redacted logs/metrics. Add CLI/Desktop binding contracts without implementing a second scheduler.
11. **Run deterministic and real integration verification.** Execute Rust/workspace checks, fake-clock exhaustive cron/DST/misfire/ledger tests, real temp-filesystem/Git tests, controlled E2EE relay tests, crash/concurrency/soak suites and three-OS no-Docker E2E.

## Data/Schemas

```text
workflow_schedules {
  schedule_id TEXT PRIMARY KEY, local_principal_id TEXT, project_id TEXT,
  definition_id TEXT, definition_version TEXT, input_template_json TEXT,
  cron_expression TEXT NULL, timezone TEXT NULL,
  enabled INTEGER, overlap_policy TEXT CHECK(skip|queue_one|parallel),
  misfire_policy TEXT CHECK(skip|catch_up_latest), version INTEGER,
  next_run_at TEXT NULL, created_at TEXT, updated_at TEXT, deleted_at TEXT NULL
}

trigger_sources {
  source_id TEXT PRIMARY KEY, schedule_id TEXT NULL, project_id TEXT,
  kind TEXT CHECK(file|git|webhook), config_json TEXT, version INTEGER,
  enabled INTEGER, last_observed_at TEXT NULL, degradation_reason TEXT NULL
}

scheduled_occurrences {
  occurrence_id TEXT PRIMARY KEY, schedule_id TEXT NULL, source_id TEXT NULL,
  scheduled_for TEXT NULL, observed_at TEXT, source_event_id TEXT NULL,
  invocation_kind TEXT CHECK(cron|file|git|webhook|manual),
  idempotency_key TEXT UNIQUE, command_id TEXT NULL,
  input_hash BLOB, state TEXT CHECK(claimed|started|queued|completed|failed|missed|unknown|skipped|denied),
  workflow_id TEXT NULL, error_code TEXT NULL,
  claimed_at TEXT, started_at TEXT NULL, completed_at TEXT NULL,
  UNIQUE(schedule_id, scheduled_for),
  UNIQUE(source_id, source_event_id)
}

webhook_replay_ledger {
  provider TEXT, provider_event_id TEXT, received_at TEXT, payload_hash BLOB,
  state TEXT, PRIMARY KEY(provider, provider_event_id)
}
```

Nullable cron/source uniqueness is supplemented by source-kind-specific constraints/application invariants for manual occurrences. Large path/payload manifests use blobs and hashes; webhook raw payloads are encrypted in transit and never logged after decryption.

## Events

- `SCHEDULE.CREATED|UPDATED|PAUSED|RESUMED|DELETED|RUN_NOW_REQUESTED` — schedule/version/source and command receipt.
- `SCHEDULE.OCCURRENCE.CLAIMED|STARTED|COMPLETED|FAILED|MISSED|UNKNOWN|SKIPPED|DENIED` — occurrence/source/scheduled time/workflow/error category.
- `TRIGGER.FILE.OBSERVED|COALESCED|REJECTED`, `TRIGGER.GIT.OBSERVED|DEDUPLICATED|REJECTED` — bounded source/path/ref metadata and reason.
- `TRIGGER.WEBHOOK.HELD|RECEIVED|AUTHENTICATED|REPLAYED|EXPIRED|REJECTED` — provider/event ID/hash and relay state, no plaintext payload.
- Canonical `WORKFLOW.STARTED|PAUSED|COMPLETED|FAILED`, `DECISION.*`, `ACTION.GATE.*`, `PROVIDER.*`, `COST.*` events carry occurrence correlation.

## TDD Test Plan

- **Cron fake-clock tables** — multiple expressions/timezones, invalid input, next-run stability, DST gap/overlap, pause across fire time, restart, skip vs latest-one catch-up and no burst storm.
- **Ledger concurrency/crash matrix** — many ticks claim one occurrence; kill after claim before start, after workflow start before ledger update, after completion before response; reconcile or mark unknown without refire/duplicate workflow.
- **Run-now/overlap races** — manual distinct from scheduled, simultaneous run-now receipts, skip/queue-one/compatible parallel, bounded queue, current policy/input and immutable history.
- **File integration** — real temp roots on three OSes, include/exclude/event kinds, rename/chmod bursts, debounce/coalesce, symlink/root escape, ignored/secrets path policy, bounded manifest and watcher disconnect/degradation.
- **Git integration** — real local repos/hooks, commit/head/tag/branch event identity, duplicate delivery, async nonblocking hook, ref update/force-update rules, pinned revision and unregistered repo rejection.
- **Webhook security/offline** — encrypted held envelopes, daemon offline/reconnect/backlog, valid/invalid signature/timestamp, provider replay, expired/tampered payload, keychain secret non-leakage and relay inability to invoke/decrypt.
- **Governance/quota** — current global/action policy, AlwaysHuman at 100, non-suspendable background deny/audit, waiting decision, disabled source, budget/quota exhaustion and payload-as-untrusted-input attempts.
- **Admin/history/API tests** — pause/resume/delete/run-now receipts, next/last/counts/errors/held status, stable pagination and preserved history after definition deletion.
- **Soak/performance** — thousands of due occurrences/source events/restarts with bounded memory/backlog, no duplicate source invocation, responsive status and standard three-OS no-Docker checks.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — deterministic durable cron | Steps 1, 3 | Fake-clock expression/timezone/DST tables |
| 2 — at-most-once ledger | Steps 2, 4 | Concurrent claim and full crash-boundary matrix |
| 3 — bounded visible misfire/recovery | Steps 3–4 | Skip/latest-one/restart/unknown/no-storm tests |
| 4 — scoped coalesced file triggers | Step 6 | Real filesystem/path-escape/burst tests |
| 5 — validated deduped Git triggers | Step 7 | Real repo/hook/ref/revision/dedupe tests |
| 6 — optional encrypted replay-safe webhooks | Step 8 | Controlled relay/auth/replay/tamper/offline tests |
| 7 — explicit run-now/overlap | Step 5 | Manual identity/race/queue/parallel tests |
| 8 — canonical workflow/governance path | Steps 4, 9 | Effect/dial/quota/decision/untrusted-payload tests |
| 9 — inspectable controllable sources | Steps 5, 10 | Admin/history/status/pagination/audit tests |
| 10 — deterministic and cross-platform verification | Step 11 | Fake-clock, real integration, soak and three-OS checks |

## Risks & Mitigations

- **Crash after claim loses a scheduled run.** Mitigation: this is the explicit at-most-once trade-off; reconcile known workflow IDs, expose unknown/missed prominently and offer distinct run-now rather than unsafe automatic refire.
- **Workflow starts but occurrence is not updated, then restart duplicates it.** Mitigation: occurrence ID is workflow idempotency key; query/reconcile by that key before any new dispatch and test the exact boundary.
- **DST/catch-up logic fires a storm.** Mitigation: named timezone library, injectable clock, skip/catch-up-latest-only policies and exhaustive fake-clock tests.
- **File watchers trigger on secrets or outside roots.** Mitigation: canonical roots, symlink/policy filters, explicit ignored/secret path rules and adversarial filesystem tests.
- **Webhook relay becomes a trusted invocation path.** Mitigation: encrypted envelope transport only, daemon/provider authentication, timestamp/replay ledger and no direct relay RPC authority.
- **Git hooks disrupt normal developer commands.** Mitigation: explicit non-destructive install, asynchronous enqueue/return, no hook-controlled workflow shell execution and failure behavior tests.
- **Schedules overload providers/worktrees.** Mitigation: conservative skip/queue-one defaults, bounded parallel opt-in, quota/budget checks and soak metrics.
