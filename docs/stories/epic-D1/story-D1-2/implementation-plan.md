# Implementation Plan — Story D1-2: Interactive TUI & Headless Service Parity

## Scope & Deliverable

Deliver the legacy terminal experience on top of `DaemonClient`: command registration and flags, interactive issue selection, streaming session layout, pending plan/decision rendering, the complete slash dispatcher, dry-run, one-shot issue processing, status, init/upgrade integration, and a headless service-mode controller. The CLI owns rendering and user input only. Polling leases, workflow checkpoints, approvals, health, and execution are daemon-owned and recoverable after the CLI exits.

## Pre-Reading

- `docs/stories/epic-D1/story-D1-2/D1-2-interactive-tui-and-headless-service-parity.md` — acceptance criteria and compatibility boundaries.
- `docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md` — command table, TUI layout, slash commands, output modes, and exit codes.
- Companion repo `Tamma/packages/cli/src/commands/start.tsx` — legacy service/interactive/dry-run branches and run-loop behavior.
- Companion repo `Tamma/packages/cli/src/index.tsx` — exact Commander options and defaults.
- Companion repo `Tamma/packages/cli/src/commands/registry.ts`, `process-issue.ts`, `status.tsx`, `init.tsx`, and `upgrade.ts` — behavior to preserve.
- Companion repo `Tamma/packages/cli/src/components/{SessionLayout,IssueSelector,PlanApproval,EngineStatus,LogArea,CommandInput}.tsx` — component contracts and rendering.
- D1-1 and Epic D2 client/workflow/decision RPC contracts; D4-5 governance semantics for decisions that service auto-approval cannot resolve.

## Design Decisions

- **D1 — A daemon workflow generation, not a process-local callback, backs every pending approval.** `PlanApproval` receives a decision ID and immutable revision. Responses include the expected revision and command ID so reconnects and competing surfaces cannot double-resolve.
- **D2 — Legacy `EngineState` becomes a projection mapping.** The wire retains richer workflow phases; one pure mapper renders the ten legacy labels. Unknown future phases render a safe generic active state and retain the raw phase in verbose output rather than crashing the TUI.
- **D3 — Issue selection is a daemon operation with a durable selection receipt.** The client displays candidates; the chosen issue and inclusion/exclusion snapshot are submitted once. A reconnect refetches the pending selection/workflow rather than starting another.
- **D4 — Dry-run is a workflow capability with hard effect barriers.** The daemon creates a dry-run scope that permits read/model/plan operations and audit documents but denies worktree writes and external effects. Auto-approval applies only to the internal planning gate, not governance floors.
- **D5 — Service mode owns a namespaced run-loop lease, not the daemon.** The lease identifies the service client and config fingerprint. SIGTERM requests `engine.run_loop.stop` for that lease. Workflows not owned by the lease continue; daemon shutdown is a separate administrative operation.
- **D6 — Legacy auto-approval means eligible plan decisions only.** Always-escalate and policy-gated effects remain pending. Service logs the pending decision and health state; non-interactive `process-issue` returns exit `9` when no further progress is possible.
- **D7 — TUI exit and workflow stop are separate key paths.** Ordinary window/process detach leaves work running; `/stop` explicitly stops the owned run loop/workflow after confirmation. `q` in plan approval follows the displayed legacy path and emits an explicit audit reason so behavior is not ambiguous.
- **D8 — Extended slash commands use small facades now and owning stories later.** D1-2 defines `/dial`, `/budget`, `/provider`, `/desktop`, `/inbox`, and `/replay` adapters against canonical RPCs; unavailable features return typed `not_implemented` during incremental builds, never fake success. Completion of D1-4/D1-5 removes those temporary availability limits.

## Implementation Steps

1. **Add golden command characterization.** Capture legacy help, defaults, validation errors, dry-run sections, service log mode, and applicable exit codes. Wire the extracted Commander entry to a command-context factory providing `DaemonClient`, resolved config, output writer, and cancellation.
2. **Create workflow projection types and mappers.** Implement pure mappings for engine state, issue summary, stats, provider/quota summary, pending decision, connection health, and current cursor. Assert unknown-phase fallback and timestamp/cost formatting.
3. **Refactor `EngineStatus`, `LogArea`, and `SessionLayout`.** Subscribe to daemon snapshots/deltas, clean up subscriptions on unmount, render reconnecting state, bound local log history, and preserve existing compact labels. Ensure terminal resize and no-color paths remain deterministic.
4. **Implement durable interactive selection.** Add `issues.candidates` and `workflow.start_for_issue` RPC adapters, label/exclusion handling, ten-item selector, Skip, empty/single candidate behavior, and selection command receipts. Remove temporary platform monkey-patching used by the old run loop.
5. **Implement pending plan/decision flow.** Replace the approval promise ref with daemon decision snapshots. Preserve `y/n/s/q`, rejection feedback, skip semantics, and all plan fields. Submit `decision.respond` idempotently and handle `409` by refreshing the current workflow.
6. **Implement dry-run orchestration.** Add `workflow.dry_run` with a server-side effect policy and streaming phase updates. Render the legacy plan text from the returned typed Plan/document view, dispose only client resources, and assert no write/push/PR calls occur.
7. **Build the slash dispatcher around RPC interfaces.** Port `/status`, `/approve`, `/reject`, `/skip`, `/pause`, `/resume`, `/stop`, `/logs`, `/config`, and `/help`; add extended command parsers, argument validation, contextual availability, and redacted output. Keep local `/logs` filtering explicitly local.
8. **Implement interactive attach and pause/resume.** Subscribe by workflow ID/cursor, pause/resume through persisted workflow commands, and restore pending decisions after reconnect. Ordinary exit unsubscribes; `/stop` issues the explicit governed stop command.
9. **Implement service mode.** Add no-Ink structured output, run-loop lease acquisition, eligible auto-approval, polling status, health/sentinel adapter, abortable waits, and idempotent SIGINT/SIGTERM shutdown with a bounded grace period. Incomplete config retains legacy idle behavior where required but reports actionable diagnostics.
10. **Implement `status` and `process-issue` results.** Add stable human/JSON serializers, App/PAT validation, workflow waiting-state mapping, and all documented exit categories. Keep update checks and incidental notices on stderr or human-only output.
11. **Port init and upgrade handlers to daemon contracts.** `init` registers the current repo and writes selected layers without printing secrets; upgrade calls the signed coordinated flow. Detailed import/re-auth is D1-3 and updater internals are D5-1.
12. **Verify built behavior end to end.** Run component/unit/integration suites, package typecheck/lint/build, real daemon dry-run and service runs, one-shot issue cases, reconnect/kill tests, and OS-specific terminal/signal tests. Compare legacy golden outputs and inspect effects to prove dry-run/service ownership boundaries.

## Data/Schemas

```text
WorkflowSummary {
  workflowId, generation, projectId, issue?: { id, number, title, labels },
  phase, legacyEngineState, createdAt, startedAt, updatedAt,
  stats: { issuesProcessed, totalCostUsd, startedAt },
  provider?: { instanceId, driverKind, quotaSummary },
  autonomyLevel, currentSeq
}

IssueCandidatesRequest { projectId, configGeneration, includeLabels, excludeLabels }
IssueSelectionCommand { commandId, projectId, issueId, candidateSnapshotHash }

Decision {
  decisionId, workflowId, subjectDocumentId, revision,
  kind: plan | document | action | escalation,
  state: pending | accepted | revision_requested | rejected | escalated,
  plan?: DevelopmentPlanView, requestedAt, expiresAt?
}

DecisionResponse { commandId, decisionId, expectedRevision, response, feedback? }

RunLoopLease { leaseId, ownerClientInstanceId, configFingerprint,
               state: active | paused | draining | stopped, fencingToken }
```

JSON output is versioned with `schemaVersion: 1`, `workflowId`, `state`, optional `decisionId`, `pr`, `checks`, `error`, and `replay: false`. The daemon persists decisions, leases, and receipts; Ink keeps only ephemeral rendering state.

## Events

- Reuse `WORKFLOW.STARTED|PHASE_CHANGED|PAUSED|RESUMED|STOPPED|COMPLETED|FAILED` for execution.
- Reuse `DECISION.REQUESTED|RESOLVED|CONFLICTED` for plan and action responses.
- `ENGINE.RUN_LOOP.LEASE_ACQUIRED|PAUSED|RESUMED|DRAINING|STOPPED` records service ownership.
- `WORKFLOW.DRY_RUN.STARTED|PLAN_PRINTED|COMPLETED` always carries `dryRun: true` and the denied-effect count if any were attempted.
- `CLI.COMMAND.*` supplies command duration/exit audit without prompt/plan secret duplication.
- `SESSION.STREAM.RESYNCED` records snapshot fallback and cursor, not full log contents.

## TDD Test Plan

- **Commander golden tests** — all legacy flags/defaults, aliases, invalid modes/numbers, old invocation compatibility, help snapshots, and no accidental required daemon flag.
- **`IssueSelector` component tests** — ten-item truncation, labels/relative age, Skip, keyboard selection, sole/empty candidates, exclude labels, and exactly-once submission.
- **`EngineStatus` mapping tests** — every legacy enum label, all richer daemon phases, unknown-phase fallback, issue/stats/cost/uptime, compact layout, reconnect display, and no-color output.
- **`PlanApproval` tests** — every plan field, `y/n/s/q`, optional rejection feedback, double-key suppression, reconnect with same decision, stale revision conflict, and daemon receipt persistence.
- **Slash registry tests** — every legacy and extended command, args/feedback, unknown input, wrong context, paused state, redaction, and one RPC with stable command ID per invocation. `/logs` alone remains local.
- **Dry-run integration** — verify phase order and printed sections; fail if worktree write, Git push, PR create, merge, deployment, or non-dry-run approval RPC occurs; test no-issue and provider/plan failures.
- **Service integration** — no Ink/ANSI UI, auto-approval eligibility, mandatory decision exit/wait, health and config-invalid idle, poll/pause, SIGTERM lease scope, grace timeout, and survival of unrelated workflow/daemon.
- **Reconnect soak** — drop socket during each workflow phase and during decision submission; assert cursor/snapshot recovery, one persisted stream, unchanged pending decision, and no repeated model turn.
- **`process-issue` process tests** — App and PAT validation, all exit codes `0/2/3/4/5/6/7/8/9/10/11/130`, stable JSON stdout, diagnostics on stderr, and workflow/PR fields.
- **Cross-platform E2E** — packaged CLI + real daemon for `start -i`, dry-run, attach, service and status on macOS, Windows, Linux; include terminal resize and service signal equivalents.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — command/flag parity | Step 1 | Commander golden/help/process tests |
| 2 — issue selection | Step 4 | Selector component + daemon integration tests |
| 3 — dry-run semantics/output | Step 6 | Effect-barrier integration and golden plan output |
| 4 — recognizable engine status | Steps 2–3 | Exhaustive mapper/component tests |
| 5 — PlanApproval over IPC | Step 5 | Keyboard, reconnect, conflict and receipt tests |
| 6 — complete slash registry | Step 7 | Per-command dispatcher and RPC contract tests |
| 7 — headless service behavior | Step 9 | Real service lease/health/signal integration |
| 8 — status/process-issue scripting | Step 10 | Stable JSON and full exit-code process matrix |
| 9 — lossless stream recovery | Steps 3, 5, 8 | Disconnect/reconnect soak across phases |
| 10 — packaged cross-platform parity | Steps 1, 12 | Standard checks plus three-OS built-artifact E2E |

## Risks & Mitigations

- **Rich daemon workflows do not map cleanly to ten legacy states.** Mitigation: one pure compatibility projection with raw phase retained and unknown-phase fallback; do not flatten the wire model itself.
- **Auto-approval accidentally overrides governance.** Mitigation: daemon decides eligibility, mandatory actions stay pending, and negative tests cover dial 100 and service mode together.
- **Interactive disconnect restarts a model turn or loses approval.** Mitigation: durable decisions/bookmarks, receipt IDs, cursor resync, and fault injection around every commit boundary.
- **Service SIGTERM kills unrelated work.** Mitigation: namespaced run-loop lease and explicit ownership tests; never equate client process lifetime with daemon lifetime.
- **ANSI/output snapshots become brittle.** Mitigation: test semantic component state separately from a small set of intentional golden render cases; JSON schemas are independently versioned.
- **Temporary not-implemented extended commands ship silently.** Mitigation: explicit typed availability response and release checklist requiring D1-4/D1-5 closure; no success placeholders.
- **Dry-run writes audit state and is mistaken for a mutation failure.** Mitigation: define the allowed audit/document set in the effect policy and assert all source/external worktree effects remain absent.
