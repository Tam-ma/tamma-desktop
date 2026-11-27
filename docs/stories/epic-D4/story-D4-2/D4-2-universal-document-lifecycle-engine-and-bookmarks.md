# Story D4-2: Universal Document Lifecycle Engine & Bookmarks

Status: drafted

## User Story

As a **workflow author and local daemon operator**,
I want one native Rust `DocumentLifecycle` engine that produces, validates, repairs, reviews, revises, and accepts any registered document through resumable bookmarks and latest-state crash re-entry,
So that every ADL workflow gets consistent quality gates and escalation lineage without bespoke parse loops, duplicate work after restart, or approval branches that bypass the Orchestrator.

## Priority

P0 — This is the common execution substrate for D4-3 and the acceptance channel for D4-4/D4-5. Inconsistent loops or non-resumable phases would undermine every autonomous workflow built on top.

## Scope

- Implement a generic Rust lifecycle runner over D4-1 envelopes/registry with runtime review/round policy and provider-dispatch adapters.
- Implement deterministic validation feedback and bounded inner repair, unified single/panel Review, bounded revision rounds, and mandatory orchestrator-routed acceptance.
- Persist operation journals, lifecycle transitions, bookmarks, attempt counters, review rounds, acceptance requests, and typed outcomes transactionally with DCB events.
- Implement `ComputeReEntryPosition`, fencing, idempotent resume, and a structural resumability test for lifecycle-based workflows.

Out of scope: concrete ADL phase graphs (D4-3), Orchestrator decision logic/tool implementations (D4-4), autonomy/action policy storage and Task View UI (D4-5), and human visual document review (D5).

## Acceptance Criteria

1. **One generic state machine serves all 17 types.** A lifecycle run accepts a registered `DocumentTypeKey`, lineage/producer context, structural policy, and provider/reviewer bindings. It executes `produce → validate → review → accept` without type-specific control-flow forks; Prose differs only in validator/prompt content. Workflow declarations type-check their consumed/produced documents.
2. **Production and validation are durable.** A produce operation has a stable operation ID, role/action/provider context, input-document hashes, and native provider thread/checkpoint reference where available. The resulting Draft envelope and DCB event commit atomically. Deterministic validators return stable ordered violations before any review is requested.
3. **The inner repair ring is bounded and evidence-rich.** Invalid output starts at most the configured number of repair turns; each receives domain-phrased violations and the previous payload, creates a linked revision/attempt with producer provenance, and revalidates deterministically. Success proceeds to review; exhaustion ends in `ValidationExhausted`, never an unbounded loop or silently accepted invalid document.
4. **Single and panel review produce one unified Review.** One or many reviewers evaluate the same immutable subject revision. Reviewer identity, findings, severity/category/fix, decision and panel provenance persist in a D4-1 `Review`; blocking issues make approval impossible. A panel that cannot produce a valid/decidable unified Review returns `ReviewUndecidable` with all reviewer outputs and lineage rather than choosing a majority by hidden fallback.
5. **Revision rounds are bounded and traceable.** Review concerns create a new Draft revision linked by `supersedesDocumentId`, carrying review notes into the revise prompt. Each revise→validate→review round increments a durable counter; blocking issues cannot be accepted, and exhausted rounds end in `RoundsExhausted`. Ambiguity above the configured threshold ends in `AmbiguityAboveThreshold` with the related assessment/clarification lineage.
6. **Acceptance always involves the Orchestrator actor.** After validation/review, every run publishes an `AcceptanceRequest` containing subject and full lineage on the workflow↔orchestrator channel and suspends on a durable gate. There is no branch that skips this request and no lifecycle-embedded LLM call that impersonates acceptance. The Orchestrator routes/decides using freshly read acceptance rules and dial; the lifecycle applies only deterministic guardrails.
7. **Unhandleable outcomes are closed and escalated with lineage.** Exactly `ReviewUndecidable`, `AmbiguityAboveThreshold`, `RoundsExhausted`, and `ValidationExhausted` produce typed Escalated outcomes containing current document, all revisions/Reviews/violations, counters, producer/provider provenance, and issue/correlation context. No parse error, reviewer disagreement, or exhausted budget becomes a bare failed string.
8. **Bookmarks suspend and resume exactly one logical gate.** Waiting for clarification, review input, acceptance, revision decision, or escalation resolution persists a bookmark with run ID, phase, subject revision, attempt/round, expected event/generation, payload hash, and current cursor. Duplicate resume commands return the original receipt or conflict; a bookmark cannot resume a different document revision or be consumed twice.
9. **Crash re-entry uses latest persisted state.** `ComputeReEntryPosition` reconstructs the current phase and counters from document history, lifecycle journal, DCB events, and bookmarks. After a crash at any phase boundary, the daemon resumes the pending operation/bookmark or safely repeats an idempotent provider request using its native continuation; it never restarts the lifecycle from scratch and never commits duplicate transitions/revisions for one operation ID.
10. **Concurrency, policy, and recovery tests pass.** Daemon restart, provider timeout, stale bookmark, competing human/Orchestrator decisions, policy changes, and corrupted/missing payloads are covered. Current autonomy/action floors are read at decision time, structural policy needed for deterministic re-entry is versioned, all applicable tests run against real SQLite, and no provider/tool effect occurs during projection rebuild or replay.

## Dependencies

- **Prerequisite:** D4-1 document registry, validators, envelopes, state/outcome vocabulary, store, and lineage.
- **Prerequisite:** D2 durable events/bookmark storage, leases/fencing, process recovery; D3 provider dispatch and native thread/checkpoint continuity.
- **Contract partner:** D4-4 Orchestrator channel and D4-5 acceptance rules/dial/decision receipts.
- **Feeds:** D4-3 every document-producing ADL workflow and D4-6 resumable scheduled runs.

## Estimated Effort

8–10 days

## Dev Notes

- Repair count and review/revision round count are different budgets. Keep separate durable counters and separate exhaustion outcomes.
- Superseding a document does not rewind or erase the old envelope. The old state and Review remain lineage evidence; the new Draft carries the next attempt.
- Structural run policy (repair/review bounds, panel composition) needs a recorded version for deterministic re-entry. Autonomy and action policy are deliberately not cached for the acceptance decision.
- Replay/reprojection must be pure. Only the active runner with the correct fencing token may dispatch a provider or resume a phase.
- Provider invocation cannot be made transactionally exactly-once with SQLite. The guarantee is one logical lifecycle transition; use provider idempotency/native continuation where available and record uncertain in-flight outcomes for safe reconciliation.
