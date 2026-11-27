# Implementation Plan — Story D4-5: Autonomy Dial, Task View & Action Governance

## Scope & Deliverable

Deliver the canonical local Autonomy Dial, document acceptance-rule resolver, exhaustive native Action Catalog and monotone threshold/floor evaluator, enforcement at every daemon effect seam, durable Task View and four decision commands, scoped action authorizations, and canonical policy/inbox RPCs. Include startup/CI drift sweeps, non-swallowing denial audit, fresh-read behavior, and cross-surface concurrency/fail-closed tests.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-5/D4-5-autonomy-dial-task-view-and-action-governance.md` — acceptance criteria and separation of policy domains.
- `docs/stories/epic-D4/README.md` — dial/floor, Task View and human intent/policy/exceptions principles.
- Companion repo `Tamma/docs/stories/epic-43/README.md` — composite ActionKey, 16 groups, MinAutonomy, AlwaysHuman, max-composed floors, seams and MCP limitation.
- Companion repo `Tamma/apps/tamma-elsa/src/Tamma.Core/Actions/*` and `Documents/Policy/*` — wire/default/guardrail/fixture reference.
- D4-2 acceptance/bookmark/decision needs, D4-3 effect sites, D4-4 Orchestrator/tool gateway and D4-6 background/schedule seams.
- D2 command receipts/store transactions/audit and D1-4/D5-2/D7 consumer contracts.

## Design Decisions

- **D1 — Two resolvers share one dial constant but not one policy row.** `AcceptancePolicyResolver` computes effective per-document acceptor/dial/reviewer rules. `ActionPolicyResolver` computes global-dial group/action thresholds and floors. A document override never implicitly lowers Git/deploy/MCP policy.
- **D2 — Threshold storage is level-independent.** `MinAutonomy` integer per scope; group/action absence inherits. `AlwaysHuman = 101` is valid internally. UI/CLI edits at a displayed level write thresholds rather than a 31-level matrix.
- **D3 — Local resolution is monotone across floors.** Principal ladder: action override → group override → shipped default using first-present semantics. Independent shipped/platform ceiling and legacy/imported always-escalate floor combine via `max`; `enabled` combines conservatively and no base row can erase a shipped human acceptor floor.
- **D4 — Native capabilities register at their performing seam.** Catalog descriptors name stable performer bindings; executor registries and CI sweeps compare real native tools/effects/RPC mutations/workflows/background actors against descriptors both directions. Unknown native tool/action denies at runtime and fails build/startup where statically detectable.
- **D5 — Gate outcomes distinguish allow, deny, and human-required.** Suspendable workflow/tool paths create a pending decision/bookmark. Non-suspendable background actors deny. Mutating RPC returns conflict/human-required rather than `202` success. Policy snapshot unavailable is fail-closed and distinguishable from “no override row.”
- **D6 — Task View completion and effect authorization are atomic with their bookmark/ledger.** Decision response updates decision, consumes/resumes bookmark and appends audit/event in one transaction. Effect execution later redeems a matching scoped authorization without re-executing during replay.
- **D7 — Human authorization binds immutable effect intent.** Hash canonical action arguments plus repo/base/head/subject/document revision and generation. Remote retry reconciliation may reuse it; changed arguments/revisions cannot.
- **D8 — Dynamic MCP remains coarse and conservative.** All `mcp__<server>__<tool>` calls map to `effect:mcp.tool.invoke`, shipped AlwaysHuman. This does not create a generic allowance for other unknown tools.

## Implementation Steps

1. **Port dial and policy vocabulary.** Implement `AutonomyDial` constants/default/wire validation, AlwaysHuman, ActionNamespace/ActionKey, 16 ActionGroup values, risk/descriptor/provenance types, acceptance-rule requirements and exact wire/drift tests.
2. **Build the native Action Catalog.** Register all D4/D2/D3 native agent/document/tool/effect/automation/platform-task capabilities, exactly one group each, shipped thresholds/floors and performer bindings. Add duplicate/orphan/empty-group/count/wire and bidirectional performer sweep tests.
3. **Add local policy storage.** Create action assignments, acceptance base/per-document rules, global dial, action authorization ledger and policy generation/migration records keyed to the explicit local principal (no tenant schema). Add safe defaults/import mapping and source provenance.
4. **Implement pure resolvers and fresh-read repositories.** Resolve document acceptance rules/floors and action group/action thresholds/floors, distinguish missing vs unreadable policy, emit provenance and policy generation, and read current values at each gate. Cache only with authoritative generation/fail-closed invalidation if needed for performance.
5. **Enforce at all daemon seams.** Integrate tool gateway before dispatch, workflow/effect runner before journalized effect, filesystem/process/Git/PR/merge adapters, background/scheduler tick, and mutating RPC application services. Return typed allow/deny/human-required and append enforced-denial audit non-swallowingly.
6. **Implement Task View projection and queries.** Project pending/resolved decision items with lineage/subject/severity/bookmark/age/badge/notification state and local visibility. Provide bounded filters, detail and unread/count APIs shared with D5-2 and CLI/Mobile.
7. **Implement four decision commands.** Add Accept, Request Revision, Reject and Escalate with exact revision/command IDs, guardrails, feedback validation, lifecycle resume/revise/reject/escalate handling and action authorization creation. Ensure self-decision cancellation and human escalation leave a safe suspended state.
8. **Implement action redemption/reconciliation.** Before an approved effect, verify exact canonical argument/subject/base/head hash, generation, expiry and unused/valid receipt; mark redemption with operation ID. Permit reconciliation of the same uncertain operation but reject changed intent or replay/projection execution.
9. **Expose policy administration and bindings.** Add get/set/clear global dial, base/per-document acceptance rules, group/action thresholds, effective preview/provenance and reset APIs; enforce floor-safe validation and audit. Wire D1-4 CLI and D5 status/inbox consumers without client-side authority.
10. **Integrate Orchestrator routing.** Supply fresh effective acceptance/action policy and eligible local principal to D4-4; validate self/human route and final decision through the same resolver/guardrails. Dial 100 may increase self-decisions only where policy permits.
11. **Add observability/recovery.** Emit policy/gate/decision/authorization events and safe metrics; recover pending tasks/bookmarks/authorizations after restart; expire/revoke stale authorizations without losing audit; keep read-only diagnostics available during policy degradation.
12. **Run complete verification.** Execute Rust/workspace standard checks, exhaustive resolver/dial/group/action tests, real seam integration, decision race/crash/replay tests, cross-surface E2E, native performer CI sweep and three-OS fault/degradation runs.

## Data/Schemas

```text
autonomy_settings { local_principal_id TEXT PRIMARY KEY, dial INTEGER NOT NULL,
                    policy_generation INTEGER NOT NULL, updated_at TEXT }

acceptance_policies {
  policy_id TEXT PRIMARY KEY, local_principal_id TEXT,
  document_type TEXT NULL,                 -- NULL = base row
  autonomy_override INTEGER NULL, acceptor_requirement TEXT NULL,
  reviewer_policy_json TEXT NULL, routing_guidance TEXT NULL,
  always_escalate_json TEXT NULL, policy_generation INTEGER,
  UNIQUE(local_principal_id, document_type)
}

action_assignments {
  assignment_id TEXT PRIMARY KEY, local_principal_id TEXT,
  scope TEXT CHECK(action|group), action_key TEXT NULL, action_group TEXT NULL,
  min_autonomy INTEGER NULL, enabled INTEGER NULL,
  source TEXT, policy_generation INTEGER,
  CHECK ((action_key IS NOT NULL) != (action_group IS NOT NULL))
}

tasks_inbox {
  decision_id TEXT PRIMARY KEY, local_principal_id TEXT, revision INTEGER,
  workflow_id TEXT, issue_id TEXT NULL, project_id TEXT NULL,
  subject_kind TEXT, subject_id TEXT, subject_revision TEXT,
  bookmark_id TEXT NULL, action_key TEXT NULL, reason TEXT,
  severity TEXT, state TEXT CHECK(pending|accepted|revision_requested|rejected|escalated),
  requested_actor TEXT, created_at TEXT, resolved_at TEXT NULL, resolution_json TEXT NULL
}

action_authorizations {
  authorization_id TEXT PRIMARY KEY, decision_id TEXT, action_key TEXT,
  subject_hash BLOB, arguments_hash BLOB, generation INTEGER,
  operation_id TEXT NULL, expires_at TEXT NULL, redeemed_at TEXT NULL,
  receipt_id TEXT UNIQUE
}
```

Always-escalate/shipped floor provenance is represented without allowing base rows to overwrite it. `command_receipts` and DCB events are D2-owned. Argument hashes never contain raw secrets; secret references are canonical opaque IDs and secret values are excluded.

## Events

- `AUTONOMY.DIAL.UPDATED.SUCCESS|FAILED` — old/new global value, actor surface and policy generation.
- `ACCEPTANCE.POLICY.UPDATED|RESET` — document/base key and safe changed-field provenance.
- `ACTION.POLICY.UPDATED|RESET` — action/group/old/new threshold/source; no secret args.
- `ACTION.GATE.ALLOWED|HUMAN_REQUIRED|DENIED` — action key, seam, dial/threshold/provenance, operation ID; enforced denial append cannot be swallowed.
- `DECISION.REQUESTED|ACCEPTED|REVISION_REQUESTED|REJECTED|ESCALATED|CONFLICTED` — decision/revision/bookmark/task/receipt and safe feedback blob reference.
- `ACTION.AUTHORIZATION.ISSUED|REDEEMED|EXPIRED|REJECTED` — action/argument hash/generation/operation, never raw credential or unbounded args.

## TDD Test Plan

- **Dial/wire drift** — one constant/default, `70/100` accepted and invalid boundaries rejected, AlwaysHuman `101` internal only, all clients receive constants and no UI hardcoding fixture drift.
- **Acceptance resolver matrix** — all 17 types, base/per-document overrides, source provenance, human floor vs broad/base lowering, reviewer/routing behavior and fresh mid-run updates.
- **Action catalog drift/sweeps** — exact 16 groups, every descriptor one nonempty group, composite key round-trips, performer-to-descriptor and descriptor-to-performer coverage, unknown native action and MCP special family.
- **Threshold resolution exhaustive/property tests** — every dial/action default, action > group > default inheritance, max-composed shipped/platform/legacy floor, enabled behavior, source provenance and monotonicity under broader config/import.
- **Seam integration** — tool, workflow effect, file/process, Git/PR/merge, mutating RPC and scheduler/background paths at allow/deny/human-required/degraded states; no false success and non-swallowing denial audit.
- **Task View projection** — visibility, pending/resolved filters, lineage/detail/badges/unread/notifications, no duplicate item after request redelivery and cross-surface query equivalence.
- **Four response semantics** — Accept guardrail/bookmark/action permit, Request Revision feedback/bounds/exhaustion, Reject no effect, Escalate local-human/self-decision cancellation/suspension and safe feedback handling.
- **Decision concurrency/crash** — CLI/Desktop/Orchestrator/Mobile doubles race exact revisions; first valid wins, retry original receipt, stale 409, bookmark once and decision event once across restart.
- **Authorization scope** — same uncertain operation reconciliation allowed; changed action args/base/head/document revision/generation/expiry rejected; replay/projection does not redeem or execute again.
- **Fail-closed/degraded/MCP tests** — policy unreadable vs missing, native unknown tool, MCP default approval at 100, non-suspendable actor denial, recovery and no audit gap.
- **Cross-OS E2E/performance** — mid-run dial/floor changes, CLI/Desktop/Orchestrator flows and fresh resolver latency under representative policy/catalog sizes without stale caching.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — one fresh-read dial contract | Steps 1, 4, 9 | Wire/drift/boundary/mid-run tests |
| 2 — per-document acceptance overrides | Steps 3–4 | All-type precedence/floor/provenance matrix |
| 3 — exhaustive native Action Catalog | Step 2 | 16-group/count/wire/bidirectional performer sweeps |
| 4 — monotone threshold/provenance | Steps 3–4 | Resolver exhaustive/property tests |
| 5 — unlowerable always-escalate/MCP floor | Steps 2–5, 10 | Dial-100/base/import/service/MCP bypass tests |
| 6 — enforcement at every seam | Step 5 | Real seam allow/deny/wait/degraded/audit integration |
| 7 — durable shared Task View | Step 6 | Projection/visibility/badge/redelivery tests |
| 8 — exact four response actions | Step 7 | Response/bookmark/revise/reject/escalate tests |
| 9 — race-safe decisions/scoped authorization | Steps 7–8 | Competing-client/crash/hash/expiry/replay tests |
| 10 — cross-surface governance E2E | Steps 9–12 | Three-OS policy/race/fault/performance suite |

## Risks & Mitigations

- **Document dial overrides accidentally weaken external effects.** Mitigation: separate resolvers/policy rows and explicit tests proving document overrides do not alter Git/deploy/MCP thresholds.
- **A base/group update silently lowers a floor.** Mitigation: `max()` composition for independent floors, shipped human-acceptor guards and explicit per-action intent; property tests cover all precedence combinations.
- **New native capability bypasses the catalog.** Mitigation: performer-bound registry, startup/build bidirectional sweeps and fail-closed unknown native dispatch; review judgment remains necessary for capabilities grown inside an existing performer.
- **Human approval is reused for changed dangerous arguments.** Mitigation: canonical subject/argument/base/head/generation hash and single-operation redemption ledger with changed-intent tests.
- **Policy cache serves stale permissive values.** Mitigation: authoritative generation and fail-closed degraded state; fresh-read/mid-run tests and conservative invalidation.
- **Background actor cannot wait for a person.** Mitigation: non-escalatable descriptor validation and audited deny rather than fake pending success.
- **Task View response races double-resume a lifecycle.** Mitigation: one transaction for decision revision/receipt/bookmark and competing-client/crash tests.
- **MCP dynamic enumeration creates an automation hole.** Mitigation: one coarse AlwaysHuman family by default; no similar runtime tolerance for other unknown native tools.
