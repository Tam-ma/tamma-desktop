# Story D15-2: Full & Local Triage Role Fix & Specialist Vote Extraction

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **Full `desktop-triage` (`Tamma.ElsaServer/BrainCell/DesktopTriagePolicy.cs`, `RolePhaseMap.cs`):** Fix to match `TriageItemCycleWorkflow.cs`: `mark`/`split.create`/`labels.write`/`unmark` (`orchestrator` bookkeeping, no LLM); `triage.context` → `developer` (`triage-context-scan`); `ambiguity.*`, `decision.ac`, `decision.draft` → `product_owner`; `decision.review.*` → 4 specialist seats (`developer` [`triage-defect`], `tester` [`triage-defect`], `pentester` [`assess-vulnerability`], `devops` [`diagnose-incident`]), each selecting from its own Settings model list; `split.decompose` → team split per **D-1**.
2. **Separate review operation from `Role::Reviewer` (`brain_exec.rs:613`):** Add explicit review-operation metadata (`review_vote` / `output_schema`) on `StepDirective` so `DaemonExecutor` extracts `review_approved` votes on any specialist role turn, not only `Role::Reviewer`.
3. **Update client & gateway triage sanitizers (`tamma-brain-client/src/triage.rs`, `tamma-brain-protocol/src/triage.rs`):** Add `"decision.review.pentester"` (keeping `"decision.review.security"` only as legacy alias) and add `"executed_role"` to `ALLOWED_RECEIPT_FIELDS`.
4. **Local `adl.triage` (`tamma-workflows/src/engine.rs:679-684`, `role_prompts.rs`):** Run strictly under `"orchestrator"` and remove `"triager"`.

## Evidence & Contract Test (`CT-3`)

| Job / Seam | Measurable result | Failure case |
|---|---|---|
| Full `desktop-triage` panel & roles | 3–1 approve writes decided labels; 2–2 reject loops to `decision.draft` revise (≤2 rounds, else `tamma:needs-human`); malformed vote returns `needs_revision` and retries cleanly; each seat's `executed_role` comes from `run_turn_streaming` → `run_turn_inner` admission | Specialist vote ignored (`brain_exec.rs:613` regression), any stage running as `planner`/`reviewer`, or tally corrupted by failed vote |
| Triage sanitizers | `decision.review.pentester` accepted; `executed_role` preserved on AI turns and omitted (`None`) on bookkeeping steps | Sanitizer stripping `executed_role` or rejecting `pentester` stage |
| Local `adl.triage` | Runs end-to-end under `orchestrator` (`executed_role: Some(Orchestrator)`) and writes valid `tamma:` labels | Any reference to `"triager"` in engine, prompts, or events |

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md) · Lawh decision **D-1**
