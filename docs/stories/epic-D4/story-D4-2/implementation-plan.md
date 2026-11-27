# Implementation Plan — Story D4-2: Universal Document Lifecycle Engine & Bookmarks

## Scope & Deliverable

Deliver `crates/tamma-workflows`' generic native `DocumentLifecycle` runner, durable run/attempt/bookmark/acceptance journal, deterministic repair and unified review loops, typed escalations, latest-state re-entry, and Orchestrator acceptance-channel integration. Include fault-injection and structural tests proving that every lifecycle-based workflow is resumable and that replay/projection code performs no provider or tool effects.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-2/D4-2-universal-document-lifecycle-engine-and-bookmarks.md` — acceptance criteria.
- `docs/stories/epic-D4/README.md` — lifecycle/acceptor/resumability design principles.
- D4-1 envelope, registry, validation, state/outcome, lineage, and persistence contracts.
- Companion repo `Tamma/docs/stories/epic-39/README.md` — lifecycle diagram, typed outcomes and acceptor-as-actor rationale.
- Companion repo `Tamma/apps/tamma-elsa/src/Tamma.ElsaServer/Workflows/DocumentLifecycleWorkflow.cs` and related review/repair/re-entry implementations/tests — behavior and fixtures to port where applicable.
- Companion repo Tamma resumable-workflow standard and Clarify/DesignProposal bookmark patterns.
- D2 lease/fencing/event transaction APIs, D3 dispatch/continuation contracts, D4-4 channel envelopes and D4-5 guardrail/decision semantics.

## Design Decisions

- **D1 — A pure phase reducer plus effectful runner.** `next_state(run, persisted_event)` is deterministic and testable; the runner alone performs store/provider/channel I/O. Recovery rebuilds state through the reducer without invoking effects.
- **D2 — Every effectful phase has an operation ID and journal record.** IDs derive from run ID, phase, subject revision, and attempt/round. A committed operation result is reused; an in-flight unknown result is reconciled using provider continuation or explicitly retried under the same logical operation.
- **D3 — Structural policy is versioned per run; acceptance policy is fresh at the gate.** Repair/review limits and reviewer composition are hashed into `structural_policy_version` so crash recovery is deterministic. Dial/action floors are read by the Orchestrator/gate when acceptance is decided, never copied as an acceptance bypass.
- **D4 — Repair and revise create traceable attempts, not payload mutation.** Repair operates while seeking a valid Draft and records validation attempts. Revision after Review mints a new document ID with `supersedesDocumentId`; all prior Review/violation evidence remains linked.
- **D5 — Review panel aggregation is deterministic and typed.** Configured reviewer outputs are normalized into one Review document. Missing/invalid/conflicting required verdicts use `ReviewUndecidable`; no hidden LLM tie-breaker or implicit majority rule is added.
- **D6 — Acceptance is a two-party durable protocol.** Lifecycle stores/publishes the request then bookmarks. Orchestrator decision and Task View response resume the same acceptance bookmark through a revisioned command. Guardrails clamp blocking approvals and always-escalate classes before state transition.
- **D7 — Bookmark tokens are capabilities scoped to exact run/generation/subject.** Resume includes bookmark ID, expected generation, decision/command ID and payload hash. Tokens are opaque and logged only by ID/hash, never raw if they contain authorization material.
- **D8 — Re-entry distinguishes committed, suspended, in-flight and inconsistent states.** Committed phases advance; bookmarks wait; in-flight operations reconcile; inconsistent missing payload/hash states fail closed into a typed escalation requiring human recovery, not automatic regeneration presented as original history.

## Implementation Steps

1. **Define lifecycle run/policy/journal types.** Add phase enum, run ID, structural policy version, repair/revision counters, operation IDs, current subject/review/acceptance IDs, lineage context, and closed outcomes. Define pure legal phase transitions and drift tests.
2. **Implement the pure reducer and latest-state reconstruction.** Fold lifecycle/document/decision events into current run state. Implement `ComputeReEntryPosition` cases for every phase, committed operation, bookmark, in-flight journal row, terminal outcome, missing payload and generation mismatch.
3. **Add durable migrations and repositories.** Create lifecycle run, operation attempt, bookmark, review-round and acceptance-request records with unique operation/bookmark/generation constraints. Commit journal + document + event + projection atomically through D2's writer.
4. **Implement produce dispatch.** Resolve producer contract/role/action and provider chain, persist input hashes/continuation metadata, invoke through D3, decode the registered payload, create Draft lineage, and commit result idempotently. Do not instantiate provider SDKs in the lifecycle crate.
5. **Implement validation and the inner repair ring.** Run D4-1 validators, persist ordered violations, build bounded repair turns with previous payload/violations, and revalidate each attempt. Emit `ValidationExhausted` with full lineage at the configured limit.
6. **Implement single/panel unified Review.** Dispatch configured reviewers against an immutable subject hash, collect results, normalize one Review envelope, enforce blocking-issue invariants, persist reviewer provenance, and emit `ReviewUndecidable` for invalid/missing/irresolvable required outputs.
7. **Implement bounded revision and ambiguity escalation.** Feed Review notes into a revise operation, mint linked Draft revisions, repeat validate/review, track durable rounds, and map threshold/exhaustion conditions to the correct typed outcomes with complete evidence bundles.
8. **Implement the mandatory acceptance protocol.** Build AcceptanceRequest with subject/Review/lineage, append channel message and bookmark in one transaction, then suspend. Integrate Orchestrator/Task View decision commands, fresh policy/guardrail checks, first-completion-wins, Accepted/Rejected transitions, and revision/escalation responses.
9. **Implement durable bookmarks and resume APIs.** Cover clarification/review/acceptance/revision/escalation waits, opaque token handling, payload and generation validation, exactly-once logical consumption, original receipt/conflict responses, and notification projection hooks for Task View.
10. **Integrate daemon supervision and fencing.** Only the active run lease may dispatch effects; rebuild read models without effects on startup; reconcile in-flight provider operations; close/expire stale bookmarks safely; and keep pending gates intact across daemon upgrades/restarts.
11. **Add structural authoring gates and documentation.** Provide a lifecycle workflow descriptor used by D4-3 so each run declares consumes/produces, re-entry handler, durable waits and terminal outcomes. A build test rejects direct bespoke review/accept loops or non-durable wait calls in lifecycle-based workflows.
12. **Run full fault/quality verification.** Execute Rust/workspace standard checks, crash-at-every-boundary tests, concurrency/replay tests, all 17 type smoke lifecycles with scripted providers, real SQLite soak/restart runs, and recovery/performance benchmarks.

## Data/Schemas

```text
document_lifecycle_runs {
  run_id TEXT PRIMARY KEY, workflow_id TEXT, issue_id TEXT NOT NULL,
  document_type TEXT NOT NULL, structural_policy_version TEXT NOT NULL,
  phase TEXT NOT NULL, current_document_id TEXT NULL,
  current_review_id TEXT NULL, current_acceptance_id TEXT NULL,
  repair_attempt INTEGER NOT NULL DEFAULT 0,
  revision_round INTEGER NOT NULL DEFAULT 0,
  generation INTEGER NOT NULL, outcome TEXT NULL,
  created_at TEXT, updated_at TEXT
}

document_lifecycle_operations {
  operation_id TEXT PRIMARY KEY, run_id TEXT NOT NULL,
  phase TEXT NOT NULL, subject_revision TEXT NULL,
  attempt INTEGER NOT NULL, input_hash BLOB NOT NULL,
  provider_instance_id TEXT NULL, provider_continuation TEXT NULL,
  state TEXT CHECK(in_flight|committed|unknown|failed),
  result_document_id TEXT NULL, error_code TEXT NULL,
  started_at TEXT, completed_at TEXT NULL
}

workflow_bookmarks {
  bookmark_id TEXT PRIMARY KEY, run_id TEXT NOT NULL,
  generation INTEGER NOT NULL, phase TEXT NOT NULL,
  subject_document_id TEXT NULL, subject_hash BLOB NULL,
  payload_json TEXT NOT NULL, state TEXT CHECK(open|consumed|expired),
  created_at TEXT, consumed_at TEXT NULL, command_id TEXT NULL
}

acceptance_requests {
  acceptance_id TEXT PRIMARY KEY, run_id TEXT, bookmark_id TEXT,
  subject_document_id TEXT, review_document_id TEXT,
  lineage_blob_sha256 BLOB, state TEXT, decision_revision INTEGER,
  requested_at TEXT, resolved_at TEXT NULL, resolution_json TEXT NULL
}
```

All records carry the appropriate DCB event sequence/generation and unique constraints. Full prompt/provider payloads are capped and stored as blobs where necessary; raw credentials are never included.

## Events

- `DOCUMENT.LIFECYCLE.STARTED|REENTERED|COMPLETED|FAILED` — run/type/policy/version/current cursor.
- `DOCUMENT.PRODUCED.SUCCESS|FAILED`, `DOCUMENT.VALIDATED.SUCCESS|FAILED`, `DOCUMENT.REPAIR.REQUESTED|COMPLETED` — operation/attempt/violation counts and hashes.
- `DOCUMENT.REVIEW.REQUESTED|COMPLETED|UNDECIDABLE` — subject/reviewer/panel and unified Review ID.
- `DOCUMENT.REVISE.REQUESTED|COMPLETED|ROUNDS_EXHAUSTED` — supersedes chain and round.
- `DOCUMENT.ACCEPTANCE.REQUESTED|ACCEPTED|REJECTED|ESCALATED` — acceptance/bookmark/subject and decision actor kind, not private reasoning secrets.
- `DOCUMENT.ESCALATED.SUCCESS` with `outcome` exactly one of the four closed values and full lineage blob reference.
- `WORKFLOW.BOOKMARK.CREATED|RESUMED|CONFLICTED|EXPIRED` — scoped bookmark/generation/phase.
- `ORCHESTRATOR.CHANNEL.MESSAGE_APPENDED` remains the transport event from D4-4; lifecycle does not create a second acceptance channel.

## TDD Test Plan

- **Pure reducer table tests** — every legal/illegal phase transition, all four outcomes, counter increments, terminal behavior, duplicate/out-of-order events, structural policy mismatch, and exact re-entry position from every prefix of a lifecycle event stream.
- **All-type smoke lifecycle** — scripted valid producer/reviewer runs for each of the 17 keys prove generic control flow and typed consumes/produces bindings without bespoke branches.
- **Repair tests** — malformed structure, semantic violations, successful final repair, per-attempt lineage/provenance, exact bound, `ValidationExhausted` evidence and deterministic violation feedback.
- **Review tests** — single/panel, blocking issue cannot approve, missing/invalid reviewer response, conflicting required verdicts, unified Review validity, provenance, `ReviewUndecidable`, and no hidden tie-break.
- **Revision/ambiguity tests** — notes incorporated into next operation, new supersedes ID, old lineage immutable, exact round bound, threshold outcome and full related assessment/clarification chain.
- **Acceptance protocol tests** — request always emitted even at dial 100, no embedded acceptance LLM, bookmark suspends, Orchestrator self/human routing doubles, fresh policy read, guardrail clamp, rejection/revision/escalation, and competing decisions first-wins.
- **Bookmark property tests** — wrong run/generation/subject/hash, duplicate/resumed-after-crash, original receipt, conflict, expiration, opaque token redaction, and no cross-workflow resume.
- **Crash matrix** — kill before/after provider call, before/after document/event/journal commit, after acceptance publish before bookmark, after decision before resume, and during projection rebuild; assert one logical transition and no from-scratch restart.
- **Replay purity/source scans** — rebuilding projections and scrubbing timelines invoke zero providers/tools/Git effects; only fenced active runner can dispatch.
- **Real SQLite soak** — thousands of randomized runs/restarts/decision races maintain invariants, bounded storage/pages and acceptable recovery latency; standard three-OS Rust/workspace checks pass.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — one generic 17-type state machine | Steps 1–2, 11 | All-type smoke and pure transition tests |
| 2 — durable produce/validate | Steps 3–5 | Operation journal/atomicity tests |
| 3 — bounded repair | Step 5 | Bound/feedback/ValidationExhausted tests |
| 4 — unified single/panel Review | Step 6 | Panel/verdict/blocking/undecidable tests |
| 5 — bounded traceable revision | Step 7 | Supersedes/round/threshold outcome tests |
| 6 — mandatory Orchestrator acceptance | Step 8 | Request-at-all-dials/channel/bookmark/guardrail tests |
| 7 — closed lineage-rich outcomes | Steps 5–8 | Four-outcome evidence bundle tests |
| 8 — exactly-once logical bookmarks | Steps 3, 8–9 | Resume receipt/generation/race property tests |
| 9 — latest-state crash re-entry | Steps 2–4, 10 | Full crash-prefix matrix and restart soak |
| 10 — concurrency/policy/replay safety | Steps 8–12 | Fresh-policy, fencing, replay-purity and real SQLite tests |

## Risks & Mitigations

- **A provider call commits externally but its local result is not recorded.** Mitigation: native continuation/idempotency keys, `unknown` in-flight state, reconciliation before retry, and honest audit; guarantee one logical local transition rather than claiming distributed exactly-once.
- **Acceptance publish succeeds but bookmark creation fails.** Mitigation: one transaction for request+bookmark+event and crash tests at that exact boundary.
- **Panel aggregation hides disagreement.** Mitigation: deterministic declared rules and `ReviewUndecidable`; retain every reviewer output and never insert a hidden model tie-break.
- **Policy edits make re-entry nondeterministic.** Mitigation: version structural run policy while deliberately fresh-reading acceptance/autonomy/action policy at the decision gate.
- **A generic engine accumulates type-specific conditionals.** Mitigation: all variation lives in `DocumentType` validators/contracts/examples and runtime reviewer policy; all-type smoke and structural source tests enforce it.
- **Old bespoke loops remain as bypasses.** Mitigation: D4-3 migration inventory and build-time structural test rejecting direct review/accept loops in lifecycle-based workflows.
- **Crash recovery repeats Git or external effects.** Mitigation: lifecycle emits documents/decisions only; ADL effect phases in D4-3 have separate operation journals/governance, and replay is effect-free by construction.
