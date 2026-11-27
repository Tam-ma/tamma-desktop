# Implementation Plan — Story D4-3: Local ADL Autonomous Workflow Catalog

## Scope & Deliverable

Deliver the versioned local ADL workflow catalog, static document-interface graph validation, durable composite run executor, all issue-to-merge stages listed in the story, worktree/TDD/CI operation journals, and governed idempotent external effects. The implementation uses D4-2 sub-workflows for every typed document and produces one shared DAG/event/lineage history consumable by Orchestrator, CLI, Desktop, and scheduler.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-3/D4-3-local-adl-autonomous-workflow-catalog.md` — catalog interface matrix and acceptance criteria.
- D4-1/D4-2 document/lifecycle/bookmark APIs and D4-5 governance action keys.
- D2 system Git/worktree registry, turn checkpoints/diffs, process runner and DCB store contracts.
- D3 provider chains, quotas/failover/ContextHandoff and budget interfaces.
- Companion repo `Tamma` ADL/SingleIssueCycle, decomposition/design/planning, task creation, TDD, debugging, review, acceptance and PR workflows/tests — behavioral reference and fixtures.
- Companion repo Epic 39 workflow I/O audit and prompt registry contract-binding patterns.

## Design Decisions

- **D1 — Descriptors define static interfaces; resolved run graphs define execution.** A catalog descriptor declares inputs/outputs/effects/timeouts/re-entry. Starting a run resolves enabled optional stages and config into an immutable `graph_version`/snapshot; current governance remains dynamic at effect time.
- **D2 — Composite runs invoke stages through one runner.** `issue-to-pr` is graph composition, not another implementation. Each stage uses common `WorkflowStageContext` for store/documents/providers/git/process/governance/clock and stable operation IDs.
- **D3 — All document stages delegate to D4-2.** Stage code prepares lineage/input and awaits the lifecycle outcome. No stage parses raw model JSON privately or creates its own review/approval loop.
- **D4 — Git and external effects use journal-before-effect with reconciliation.** Record intent/idempotency key/base/head, perform through a governed adapter, then record result. On uncertain timeout/crash, query the remote/local state before retry; never assume failure means absence.
- **D5 — A turn is the code lineage unit.** Each provider/edit/test cycle captures base/head tree, changed files, test commands/results, account/thread and checkpoints. Code remains Git; Diagnosis and Review reference exact turn/diff hashes.
- **D6 — Retry budgets partition by failure fingerprint and stage.** CI retries cannot spend unlimited provider/account quota or repeat an unchanged fix. Exhaustion suspends/escalates with evidence and preserves the worktree.
- **D7 — Dry-run is a server-enforced capability set.** It permits read/model/document-audit operations through Plan only; task tracker, worktree write, test process implementation, network effects, PR and merge capabilities are absent/denied.
- **D8 — PR creation and merge are separate catalog nodes.** This gives each independent inputs, decisions, receipts, recovery and UI status while still allowing one composite run to wait at either.

## Implementation Steps

1. **Define catalog descriptors and graph compiler.** Implement stable IDs/versions, consumes/produces, optional/required inputs, effect keys, policies, timeouts, graph snapshot hash and deterministic topological validation. Add duplicate/missing/incompatible/cyclic graph tests.
2. **Implement common stage runner and journal.** Add resolved-stage state, stable operation IDs, input/output hashes, cancellation, fencing, retry budgets, heartbeat, bookmark/outcome handling, and event/projection transactions. Integrate daemon crash re-entry and graph-version checks.
3. **Implement selection/triage/context/research.** Add tracker candidate snapshot/dedupe, TriageDecision lifecycle, repository read snapshot, context/research Findings producers, evidence/source revision capture and no-work results.
4. **Implement ambiguity/clarification/acceptance criteria.** Add assessment routing, open-question bookmark/answer resume, normalized AcceptanceCriteria producer and lineage. Verify clear issues still produce criteria and unclear issues never silently invent answers.
5. **Implement decomposition/design/plan/tasks/test-spec.** Compose lifecycle calls, validate graph/file/test references, create revised Plan/task mappings through governed tracker adapters, and produce TestSpec. Implement plan-only dry-run output and effect barrier.
6. **Implement worktree allocation and TDD turns.** Acquire a D2-owned worktree at a pinned base, verify source checkout safety, run test-first/edit/test cycles through provider/tool adapters, capture each turn checkpoint/diff/commands/results/provider continuity, and support pause/failover/restart at safe boundaries.
7. **Implement local/CI verification and bounded debug.** Normalize command/CI logs into capped blobs and failure fingerprints, produce Diagnosis via lifecycle, apply bounded fix turns, rerun required checks, and escalate repeated/unresolved failures with complete evidence.
8. **Implement diff review and acceptance verification.** Compute exact base/head and turn diff IDs, run unified Review lifecycle, map AcceptanceCriteria/TestSpec/check evidence to verification Review, and route blocking/missing evidence into revision or decision outcomes.
9. **Implement governed Git/PR/merge adapters.** Add action checks and journal/reconcile for branch push, tracker updates, PR create/update, required status/review refresh and merge. Use platform idempotency keys and stable branch names; never equate PR success with merge success.
10. **Add steering, cancellation and cleanup policies.** Route Orchestrator/Chat/user steering into safe stage checkpoints, stop/cancel only owned processes, preserve decisions/documents/worktrees on pause/failure, and clean worktrees only after settle/archive policy permits.
11. **Expose catalog/run projections and contracts.** Serve DAG nodes/edges/state, stage documents/diffs/logs, current operation/decision, costs/providers, retry counters, dry-run markers, and continuation cursors to D4-4/D5 and CLI.
12. **Run end-to-end and standard verification.** Use scripted providers plus real SQLite/system Git/bare remotes and controlled tracker/CI fakes; test all story scenarios, crash/uncertain-effect matrices and no-Docker operation. Run Rust/workspace checks, three-OS E2E and graph/fixture parity CI.

## Data/Schemas

```text
workflow_catalog_descriptor {
  definitionId, version, consumes: TypedDocumentRef[],
  produces: TypedDocumentRef[], requiredEffects: ActionKey[],
  optionalStages, retryPolicy, timeoutPolicy, reentryKind
}

workflow_runs {
  workflow_id TEXT PRIMARY KEY, definition_id TEXT, graph_version TEXT,
  issue_id TEXT, project_id TEXT, current_stage TEXT, generation INTEGER,
  state TEXT, base_revision TEXT, worktree_id TEXT NULL,
  structural_policy_json TEXT, created_at TEXT, updated_at TEXT
}

workflow_stage_operations {
  operation_id TEXT PRIMARY KEY, workflow_id TEXT, stage_id TEXT,
  attempt INTEGER, failure_fingerprint BLOB NULL,
  input_hash BLOB, output_hash BLOB NULL,
  state TEXT CHECK(pending|in_flight|unknown|committed|failed),
  idempotency_key TEXT NULL, remote_reference TEXT NULL,
  error_code TEXT NULL, started_at TEXT, completed_at TEXT NULL
}

turn_checkpoints {
  turn_id TEXT PRIMARY KEY, workflow_id TEXT, worktree_id TEXT,
  base_revision TEXT, head_revision TEXT, diff_sha256 BLOB,
  provider_instance_id TEXT, native_thread_ref TEXT NULL,
  test_summary_json TEXT, created_at TEXT
}
```

DCB events/documents retain full lineage; SQL tables are projections/journals. Large CI logs, prompts and diffs use capped content-addressed blobs. Secrets, keychain values and unsanitized provider environments are never stored.

## Events

- `WORKFLOW.CATALOG.RESOLVED`, `WORKFLOW.STAGE.STARTED|REENTERED|COMPLETED|FAILED|SKIPPED` — definition/graph/stage/attempt/input-output hashes.
- `WORKFLOW.BOOKMARK.*` and `DOCUMENT.*` from D4-2 for document stages.
- `GIT.WORKTREE.ALLOCATED|RELEASED`, `GIT.TURN.CHECKPOINTED`, `GIT.PUSH.REQUESTED|RECONCILED|COMPLETED|FAILED` — exact revisions/worktree/idempotency state.
- `TEST.RUN.STARTED|COMPLETED|FAILED`, `CI.CHECK.UPDATED`, `CI.DEBUG.RETRY_REQUESTED|EXHAUSTED` — failure fingerprint/log blob refs, no unbounded stdout.
- `PR.CREATE.REQUESTED|RECONCILED|CREATED|FAILED`, `PR.MERGE.REQUESTED|COMPLETED|FAILED` — PR/action/receipt and remote reconciliation state.
- `WORKFLOW.DRY_RUN.*`, `WORKFLOW.PAUSED|RESUMED|STOPPED|COMPLETED`, `DECISION.*`, `PROVIDER.*`, `COST.*` remain canonical.

## TDD Test Plan

- **Catalog graph build tests** — exact required IDs, all consumes/produces types, duplicate/missing producer, incompatible edge, unsatisfied optional-skip graph, cycle detection, version snapshot and deterministic ordering.
- **Stage contract tests** — each matrix row's inputs/outputs/effects, event lineage, no private JSON parser/review loop, bookmark/re-entry declaration and missing-input failure.
- **Triage/research/ambiguity tests** — selection dedupe/labels, evidence and repo revision, clear/unclear routes, question suspend/answer resume, AcceptanceCriteria always produced and human intent traceable.
- **Planning/dry-run tests** — valid Decomposition/Design/Plan/TestSpec lifecycle invocation, tracker task effect gating, exact plan stop and absence of worktree writes/process/task/PR/merge effects.
- **Worktree/TDD integration** — original dirty checkout untouched, pinned base, failing-test-first script, per-turn base/head/diff/tests/account, pause/failover/restart, safe cleanup only after settle.
- **CI/debug tests** — log caps, failure fingerprints, successful bounded fix, same-failure/no-progress stop, Diagnosis lineage, quota/cost cap, exhaustion evidence and no verified PR claim.
- **Review/acceptance tests** — exact diff subject, blocking finding, missing criterion/test/CI evidence, requested revision, final accepted verification and independent gate ordering.
- **External-effect fault matrix** — timeout/crash before/after push/task/PR/merge; reconcile existing remote state by idempotency/stable refs; no duplicate branch/PR/merge and honest unknown states.
- **Governance matrix** — dial 70/100, per-doc overrides, dry-run, service auto-approval, mandatory human push/PR/merge, branch protection/review/CI denial and current policy reread.
- **Composite E2E** — clear issue success, ambiguous clarify, design/plan revision, CI recovery/exhaustion, provider quota failover, daemon kill/restart, user stop/steer, final PR and optional merge using controlled remotes; repeat on macOS/Windows/Linux without Docker.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — versioned type-checked catalog | Steps 1–2 | Graph compiler/descriptor build tests |
| 2 — evidence-based early stages | Step 3 | Selection/triage/context/research contract tests |
| 3 — ambiguity/clarification/intent | Step 4 | Clear/unclear/bookmark/AcceptanceCriteria tests |
| 4 — lifecycle planning and dry-run | Step 5 | Planning lineage and effect-barrier tests |
| 5 — isolated TDD coding | Step 6 | Real Git worktree/turn/checkpoint integration |
| 6 — bounded CI/debug | Step 7 | Fingerprint/retry/Diagnosis/exhaustion tests |
| 7 — independent review/acceptance | Step 8 | Exact-diff/blocking/criterion-evidence tests |
| 8 — separate governed external effects | Step 9 | Policy and uncertain-result reconciliation matrix |
| 9 — composable resumable observability | Steps 1–2, 10–11 | Restart/graph/projection/steering tests |
| 10 — no-Docker end-to-end | Step 12 | Controlled full issue→PR/merge three-OS E2E |

## Risks & Mitigations

- **Graph composition allows an optional skip that leaves downstream input absent.** Mitigation: compile resolved required inputs per run and fail before execution; test every optional edge combination.
- **Remote timeout leads to duplicate PR/merge.** Mitigation: stable idempotency keys/branch refs, `unknown` operation state and query-before-retry reconciliation tests.
- **Autonomous retries burn all provider quota.** Mitigation: per-fingerprint/stage/run budgets, D3 quota/cost checks, no-progress detection and typed escalation.
- **Implementation touches the user's checkout.** Mitigation: D2-owned worktree only, base/path verification on every stage/re-entry and dirty-checkout safety tests.
- **Dry-run accidentally creates tracker tasks or worktrees.** Mitigation: server capability barrier and explicit effect spy assertions, not merely UI behavior.
- **A monolithic composite duplicates stage logic.** Mitigation: descriptors and one stage runner, structural source tests, and no private document/review parser in composite code.
- **Full E2E becomes flaky due to real external services.** Mitigation: deterministic scripted providers and controlled tracker/CI/bare Git remotes for required tests; separately opt-in live-provider smoke with explicit budgets.
