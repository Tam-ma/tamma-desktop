# Story D15-2: Full & Local Triage Role Fix & Specialist Vote Extraction

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **Full `desktop-triage` (`Tamma.ElsaServer/BrainCell/DesktopTriagePolicy.cs`, `RolePhaseMap.cs`):** Fix to match `TriageItemCycleWorkflow.cs`: `mark`/`split.create`/`labels.write`/`unmark` (`orchestrator` bookkeeping, no LLM); `triage.context` → `developer` (`triage-context-scan`); `ambiguity.*`, `decision.ac`, `decision.draft` → `product_owner`; `decision.review.*` → 4 specialist seats (`developer` [`triage-defect`], `tester` [`triage-defect`], `pentester` [`assess-vulnerability`], `devops` [`diagnose-incident`]), each selecting from its own Settings model list; `split.decompose` → team split per **D-1**.
2. **Separate review operation from `Role::Reviewer` (`tammad/src/brain_exec.rs:613`):** Add explicit review-operation metadata (`review_vote` / `output_schema`) on `StepDirective` so `DaemonExecutor` extracts `review_approved` votes on any specialist role turn, not only `Role::Reviewer`.
3. **Update client & gateway triage sanitizers (`tamma-brain-client/src/triage.rs`, `tamma-brain-protocol/src/triage.rs`):** Add `"decision.review.pentester"` (keeping `"decision.review.security"` only as legacy alias) and add `"executed_role"` to `ALLOWED_RECEIPT_FIELDS` so sanitizer preserves `executed_role` on AI turns and omits it on bookkeeping steps.
4. **Local `adl.triage` (`tamma-workflows/src/engine.rs:679-684`, `role_prompts.rs`):** Run strictly under `"orchestrator"` and remove `"triager"`.

## Evidence & Contract Test (`CT-3`)

- **Measurable result:** Full triage matrix tests **(a) 3–1 approve** → writes decided `tamma:` labels & unmarks; **(b) 2–2 reject** → routes back to `decision.draft` revise (≤2 rounds, else `tamma:needs-human`); **(c) failed/malformed vote** → returns `needs_revision` and retries without corrupting tally; **(d) final labels** match `TriageLabels` with `tamma:triaging` removed. Every AI step reports `executed_role` matching the actual `ProviderHub` role; bookkeeping steps report `executed_role: None`.
- **Failure cases:** A specialist review turn whose vote is ignored (regression of `brain_exec.rs:613`), a receipt stripped of `executed_role` by the sanitizer, or any triage stage running as `planner`/`reviewer`/`triager` fails CI.

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md) · Lawh decision **D-1**
