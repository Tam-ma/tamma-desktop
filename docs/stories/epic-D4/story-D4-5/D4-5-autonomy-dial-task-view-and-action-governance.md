# Story D4-5: Autonomy Dial, Task View & Action Governance

Status: drafted

## User Story

As a **local product owner controlling how much Tamma may do unattended**,
I want a continuous Autonomy Dial from 70 to 100 with per-document acceptance overrides, an exhaustive Action Catalog with an unlowerable always-escalate floor, and a Task View where I can Accept, Request Revision, Reject, or Escalate,
So that higher autonomy reduces routine interruptions without silently removing human control over destructive or exceptional actions, and every decision resumes exactly one suspended workflow.

## Priority

P0 — This is the daemon-side safety and decision authority for CLI, Desktop, Mobile, Orchestrator, tools, schedules, and external effects. It must be live and exhaustive before broad autonomous execution ships.

## Scope

- Implement one `AutonomyDial` vocabulary, global integer setting, per-document acceptance overrides, versioned policy resolution, and fresh reads at decision/effect time.
- Implement the composite Action Catalog, 16 groups, per-group/action `MinAutonomy`, AlwaysHuman representation, shipped/imported floors, provenance, and native effect/tool/workflow/route enforcement.
- Implement local-principal Task View decision items, four response kinds, durable bookmarks/receipts, action authorization scope, notifications and audit.
- Expose canonical policy/inbox RPCs consumed by CLI, Desktop, Mobile, and Orchestrator.

Out of scope: polished Desktop visual design (D5/D6), multi-user tenant roles/RBAC, provider quota algorithms (D3), lifecycle loop internals (D4-2), and a payload-predicate policy language beyond typed action/document rules.

## Acceptance Criteria

1. **One dial contract is used everywhere.** `AutonomyDial` defines the validated range `70–100`, shipped default, wire representation, and internal `AlwaysHuman = Max + 1` sentinel. CLI/Desktop/Mobile/Orchestrator bind to the daemon-published constants rather than hardcoding modes. Invalid values are rejected, and changing the global value affects the next decision immediately without restarting a workflow.
2. **Per-document overrides affect acceptance routing deterministically.** Base acceptance rules and each of the 17 document types may have an override covering acceptor/reviewer/routing guidance and autonomy. Effective document dial and acceptor requirements carry provenance; shipped human-required floors cannot be silently lowered by a broad/base update. Document overrides do not implicitly rewrite unrelated Git/deploy/tool action thresholds.
3. **The Action Catalog exhaustively classifies native capabilities.** Composite keys cover agent actions, document types, tools, effects, automation and platform tasks. Each native descriptor belongs to exactly one of the 16 canonical groups, declares risk/effect/escalatability and performing sites, and has a behavior-appropriate shipped default. Startup/build sweeps reject missing, duplicate, orphaned or unclassified native actions and empty groups.
4. **Threshold resolution is monotone and explainable.** One `MinAutonomy` per group/action means automated iff current global dial ≥ threshold; absence means inherit, not a nullable magic value. Action override beats group override, which beats shipped default; platform/shipped ceilings and legacy/imported always-escalate floors compose with `max()` so broader config cannot loosen them. Resolved output includes threshold and source provenance.
5. **Always-escalate remains effective at dial 100.** Configured/shipped AlwaysHuman entries—including supported force-push, production deploy, destructive delete and breaking-change classes when so classified—always require a human. Neither per-document dial 100, service auto-approval, Orchestrator self-acceptance, group changes, CLI flags nor imported base policy can lower that floor. Dynamic MCP calls map to the coarse MCP action and default to AlwaysHuman until granular governance exists.
6. **Every consequential seam enforces the gate.** Model tool dispatch, workflow stage/external effects, Git/PR/merge, filesystem/process actions, scheduler/background actors and mutating local RPCs evaluate current policy before performing. Denial/human-required never returns success; background actors that cannot suspend deny with audit. Unknown native tools fail closed, policy-read degradation fails closed for consequential effects, and enforced denials emit non-swallowing audit records.
7. **Task View is a durable local-principal inbox.** Each item contains decision ID/revision, workflow/issue/project, document/action subject and lineage, requested actor/reason, age/state, blocking severity and open bookmark. Only currently pending items in the local principal's visibility scope are actionable; listing, badge counts, notifications, Chat answers and direct RPC queries use the same projection.
8. **All four response actions have exact semantics.** **Accept** validates guardrails and resumes the acceptance gate or authorizes the exact scoped action; **Request Revision** records nonempty feedback and enters the lifecycle's bounded revise path (or reports rounds exhausted); **Reject** records an optional reason and terminates/rejects the pending subject without executing its effect; **Escalate** assigns/raises the decision to the local human, cancels any pending self-decision and leaves the workflow safely suspended. No response is implemented as a client-side status-only change.
9. **Decisions and action authorizations are race-safe.** Every response carries command ID, decision ID and expected revision. The first valid completion wins atomically with bookmark/action-ledger update; retries return the original receipt and competing stale responses return `409 Conflict`. An action authorization binds action key, subject, immutable argument/base/head hash, generation and expiry/single-use scope—argument or revision changes require a new decision.
10. **Cross-surface governance E2E passes.** Tests exercise every dial boundary, per-document overrides, group/action precedence, imported floors, policy changes mid-run, all response kinds, CLI/Desktop/Orchestrator races, degraded store, MCP, scheduled/background actions and restart. No surface bypasses daemon policy, no enforced denial lacks audit, and replay/projection rebuild never executes an authorized action again.

## Dependencies

- **Prerequisite:** D4-1 types/lineage, D4-2 acceptance/bookmarks; D2 store/receipts/leases; D4-4 Orchestrator routing/tool gateway.
- **Consumers:** D1-4 CLI dial/inbox, D4-3 effects, D4-6 scheduler, D5-2 inbox/status bar and D7 remote decisions.
- **Reference:** Tamma Epic 43 Action Catalog/AutonomyDial/min-autonomy/floor semantics and Epic 39 acceptance guardrails.

## Estimated Effort

7–9 days

## Dev Notes

- Keep **document acceptance autonomy** and **action-effect autonomy** related but distinct. The former chooses who accepts a document; the latter decides whether a concrete consequential action may execute unattended.
- `AlwaysHuman` is an internal policy value, not a dial value the user can enter. Persisting a number one above Max preserves monotonic comparison and future range widening.
- “Escalate” in a single-user product routes to the explicit local human/blocking inbox; it does not invent a tenant role or another user.
- Human approval is not a broad permission mode. Bind it to exact action arguments and revisions so a retry can be reconciled but a changed push/merge cannot reuse it.
- The greenfield native runtime should fail closed for unknown native tools/actions. The Epic 43 runtime-tolerant legacy exception is not a reason to introduce an unclassified native bypass here.
