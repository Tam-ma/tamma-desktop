# Story D15-2b: Remove Desktop Full-Mode Fork & Triage-Split Overrides

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`

## Behaviour

1. **Delete Desktop's triage split rewrite (`crates/tammad/src/brain_exec/triage.rs:524-527`):** Remove `self.triage_size_fork(...)` overwriting `draft.split = Some(choice == CHOICE_SPLIT)` before returning the receipt to Brain. Desktop reports the closed `TriageReceipt` facts untouched; Brain alone decides whether to split.
2. **Remove Desktop Jev forks from Full mode (`crates/tamma-decide/src/decision/forks.rs`, `tammad/src/brain_exec.rs`, `tamma-workflows/src/engine.rs`):** In Full mode, Brain alone resolves forks (`TriageSize`, `FailureRecovery`, `ReviewResult`, `VerifyRepair`, `Notification`), retries, gates, and verdicts. Desktop invokes zero local Jev forks during Full runs.

## Evidence & Contract Test (`CT-3`)

- **Measurable result:** Full triage run where `decision.draft` returns `split: false` (and another with `split: true`) while local Jev is configured to prefer the opposite choice asserts Brain receives the unmodified `draft.split` and Brain's next directive governs whether `split.decompose` runs. Full coding/review/repair failure run asserts zero calls to Desktop `WorkflowFork` deciders.
- **Failure cases:** Any Full-mode call path that mutates `TriageReceipt.split` locally or invokes a Desktop `WorkflowFork` fails the test immediately.

## Dependencies

- [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
