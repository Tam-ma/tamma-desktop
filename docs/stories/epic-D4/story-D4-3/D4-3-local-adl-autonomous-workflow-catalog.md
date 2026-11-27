# Story D4-3: Local ADL Autonomous Workflow Catalog

Status: drafted

## User Story

As a **solo engineer running autonomous issue-to-PR work on my machine**,
I want a versioned catalog of composable ADL workflows on `tammad` covering triage through merge with typed document handoffs, isolated worktrees, TDD, CI debugging, review, and acceptance,
So that I can run the full Tamma development lifecycle locally without Docker while every stage is resumable, governed, and visible across CLI and Desktop.

## Priority

P0 — This is the product's core autonomous development capability. Typed documents and lifecycle infrastructure provide value only when composed into reliable end-to-end workflows.

## Scope

- Implement a static-interface/dynamic-composition ADL catalog and run graph snapshots in `tamma-workflows`/`tammad`.
- Implement issue selection/triage, context/research, ambiguity/clarification, acceptance criteria, decomposition/design/plan/tasks/test-spec, isolated coding/TDD, CI/debug retry, diff review, acceptance verification, and PR/merge stages.
- Use D4-2 for every document producer and D2/D3 services for worktrees, processes, providers, quotas, checkpoints, and effects.
- Add durable operation journals, bounded retries, dry-run effect barriers, pause/resume, and idempotent external-effect commands.

Out of scope: generic document engine internals (D4-2), Orchestrator reasoning/tools (D4-4), cron/trigger definitions (D4-6), visual DAG/diff/PR UI (D5), and production deployment workflows.

## Core catalog and typed interfaces

| Workflow definition ID | Consumes | Produces / durable outcome |
|---|---|---|
| `issue-selection` | Project tracker config, labels/exclusions, existing active runs | One selected issue anchor or explicit no-work result; no document. |
| `issue-triage` | Issue + tracker context | `TriageDecision`; route/priority and eligibility. |
| `context-scan` | TriageDecision + repository/worktree read view | Evidence-cited `Findings`. |
| `research` | Findings + issue questions | Ranked `Findings` linked to prior findings. |
| `ambiguity-scoring` | Issue + Findings | `AmbiguityAssessment`; clear/needs-clarification route. |
| `clarifying-questions` | AmbiguityAssessment + issue lineage | `Clarification`; durable user-answer bookmark when needed. |
| `acceptance-criteria` | Issue + Clarification (when present) + Findings | Normalized `AcceptanceCriteria` preserving human intent. |
| `issue-decomposition` | AcceptanceCriteria + Findings + Clarification | `Decomposition` with valid dependency DAG and sizing. |
| `design-proposal` | Decomposition + context Findings | `Design` with alternatives/trade-offs/recommendation. |
| `plan-generation` | Design + Decomposition + AcceptanceCriteria | `Plan` with per-task file map/dependencies/testing. |
| `task-creation` | Accepted Plan + Decomposition | Revised Plan/task mapping and tracker task projection; no second private plan shape. |
| `test-spec` | Plan + AcceptanceCriteria + task mapping | `TestSpec` binding one behavior per case to tasks. |
| `worktree-tdd` | Plan + TestSpec + accepted task selection | Git commits/turn checkpoints and test results; code is not a document. |
| `ci-debug-retry` | Turn checkpoints + test/CI failure evidence | Bounded fix commits and `Diagnosis`; typed exhaustion when unresolved. |
| `diff-review` | Base/head diff + Plan + TestSpec | Unified `Review` whose subject is the exact diff revision. |
| `acceptance-verification` | AcceptanceCriteria + TestSpec + final diff + test/CI evidence | Verification `Review` and criterion-by-criterion evidence. |
| `pull-request` | Accepted diff Review + verification + worktree/remote metadata | Idempotently created PR projection; no implicit merge. |
| `merge-pull-request` | PR + required checks + accepted merge action | One governed merge receipt and final workflow projection. |

## Acceptance Criteria

1. **The catalog is closed, versioned, and type-checked.** Every definition has a stable ID/version, static `consumes/produces`, required/optional inputs, effect permissions, timeout/retry policy, and re-entry behavior. Build tests reject unknown document keys, missing producers, incompatible edges, duplicate IDs, and enabled runtime graphs with unsatisfied required inputs.
2. **Selection, triage, context, and research preserve evidence.** Issue selection applies configured labels/exclusions and prevents duplicate active issue runs where policy requires. Triage uses closed classifications/reasoning; context/research produce ranked evidence-cited Findings linked to the same issue/workflow and repository revision.
3. **Ambiguity and clarification suspend rather than invent intent.** Ambiguity scores route according to current workflow policy; unclear work creates open-ended Clarification questions and a durable bookmark. Answers resume the same run, and normalized AcceptanceCriteria preserve the issue/human intent with traceable clarification lineage. Clear issues bypass only the question wait, not required AcceptanceCriteria production.
4. **Planning stages use the universal lifecycle.** Decomposition, Design, Plan, revised task mapping, and TestSpec pass produce/validate/review/revise/accept with full lineage. Decomposition/Plan dependency graphs are valid, every task has files/testing, TestSpec binds behaviors to tasks, and a dry-run stops after the accepted/internal-auto-approved plan print without task creation or code/external effects.
5. **Coding is isolated and test-driven.** Implementation runs only in a daemon-registered worktree tied to the workflow and base revision, protects the user's original checkout/uncommitted changes, writes/runs failing tests before implementation where applicable, and records each turn's base/head, changed files, commands, test results, provider account, and ContextHandoff checkpoints. No code document type is introduced.
6. **CI/debug retry is bounded and diagnostic.** Local tests and remote CI failures are normalized into evidence; each retry has a failure fingerprint, budget, `Diagnosis`, new linked turn/checkpoint, and rerun result. Identical unproductive failures cannot loop indefinitely; exhaustion escalates with logs, lineage and current diff rather than creating a PR claimed as verified.
7. **Diff review and acceptance verification are independent gates.** The final exact base/head diff receives a unified Review with blocking invariant; acceptance verification maps every AcceptanceCriteria item and required TestSpec/test/CI evidence to a result. Missing evidence, failing required checks, or blocking findings prevent PR/merge progression and create the appropriate revision/decision path.
8. **Push, PR, and merge are separate governed effects.** Each has an Action Catalog key, stable idempotency key and remote-result reconciliation. PR creation does not imply merge; merge additionally requires branch protection/review/CI/acceptance and current action/dial authorization. Always-escalate actions wait for a human even at dial 100 or service auto-approval, and network retry cannot create duplicate branches/PRs/merges.
9. **Runs are composable, resumable, and observable.** A run stores its catalog version and resolved graph snapshot, current stage, input/output document hashes, operation journal and bookmarks. Pause/resume/restart re-enters the latest stage without rerunning accepted documents or external effects; Chat/CLI/Desktop can inspect the same DAG, events, costs and state. Skipping optional stages is valid only when downstream required inputs remain satisfied.
10. **Local end-to-end scenarios pass without Docker.** Using real SQLite/Git worktrees and controlled tracker/provider/CI remotes, tests cover clear and ambiguous issues, requested revisions, test/CI failure and recovery, quota failover, daemon restart, dry-run, blocking review, mandatory PR/merge approval, successful PR and merge, and repeat execution without duplicate effects.

## Dependencies

- **Prerequisite:** D4-1/D4-2 typed documents/lifecycle/bookmarks; D2 Git/worktrees/processes/events; D3 providers/failover/cost; D4-5 effect governance.
- **Integration:** D4-4 acceptance/escalation channel and Chat steering; D4-6 invokes catalog entries for schedules.
- **Reference:** Tamma SaaS ADL/Elsa workflows, agent role/action taxonomy, quality gates, and CI/debug/review behavior for parity fixtures.

## Estimated Effort

8–10 days

## Dev Notes

- A composite `issue-to-pr` run references catalog definitions; it does not copy their logic into a monolithic workflow. This preserves independent reuse and graph/type tests.
- Record the resolved graph for recovery, but read current governance at each effect. Catalog/config edits apply to new runs unless an explicit migration supports an in-flight graph change.
- Every remote effect needs an uncertain-result path: after timeout, query by idempotency key/branch/PR before retrying. SQLite and GitHub cannot participate in one transaction.
- Code review and acceptance verification answer different questions. Do not collapse them into one generic “looks good” stage.
- Tracker task creation is an external effect too; dry-run and governance must include it, not just Git push/merge.
