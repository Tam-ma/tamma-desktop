# Story D15-2b: Remove Desktop Full-Mode Fork, Split & Label Overrides

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`

## Behaviour

1. **Delete Desktop's triage split rewrite (`crates/tammad/src/brain_exec/triage.rs:524-527`):** Remove `self.triage_size_fork(...)` overwriting `draft.split` before sending the receipt. Desktop sends the closed `TriageReceipt` facts untouched; Brain alone decides `split`.
2. **Delete Desktop's negative-vote draft wipe (`crates/tammad/src/brain_exec/triage.rs:380-385`):** Remove `self.triage_state().drop_draft()` after any single negative review vote (which caused Desktop to write `tamma:error` even when Brain accepted a 3–1 majority). **Brain supplies the exact final `tamma:` labels on the `labels.write` directive** (validated against `ALLOWED_TAMMA_LABELS`); Desktop only writes the labels Brain supplies.
3. **Remove Desktop Jev forks from Full mode (`tamma-decide/src/decision/forks.rs`, `brain_exec.rs`, `engine.rs`):** In Full mode, Brain alone resolves forks (`TriageSize`, `FailureRecovery`, `ReviewResult`, `VerifyRepair`, `Notification`), retries, gates, and verdicts—zero Desktop `WorkflowFork` calls during Full runs.

## Evidence & Contract Test (`CT-3`)

| Scenario | Measurable result | Failure case |
|---|---|---|
| Split override blocked | `decision.draft` emits `split: false` (and `split: true`) while local Jev prefers the opposite; Brain receives unmodified `draft.split` and dictates `split.decompose` | Desktop mutating `TriageReceipt.split` or invoking `triage_size_fork` in Full mode |
| Actual tracker writes: 3–1 majority approve | 1 negative review vote + 3 positive votes → Brain emits decided `tamma:` labels on `labels.write` → tracker receives exact Brain labels and `tamma:triaging` removed | Desktop dropping draft on the 1 negative vote and writing `tamma:error` |
| Actual tracker writes: panel reject & retry | 2–2 reject after max rounds → tracker receives Brain's `tamma:needs-human`; failed review turn retries without wiping draft and succeeds on retry | Tracker receiving stale draft labels on reject or `tamma:error` after a recovered retry |
| Full-mode Jev forks removed | Coding/review/repair failure run records zero invocations of Desktop `WorkflowFork` deciders | Any Full-mode path invoking a local Desktop Jev fork |

## Dependencies

- [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
