# Story D15-2: Full & Local Triage Role Fix & Specialist Vote Extraction

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **Full `desktop-triage` (`Tamma.ElsaServer/BrainCell/DesktopTriagePolicy.cs`, `RolePhaseMap.cs`):** Fix to match `TriageItemCycleWorkflow.cs`: `mark`/`split.create`/`labels.write`/`unmark` (`orchestrator` bookkeeping, no LLM); `triage.context` → `developer` (`triage-context-scan`); `ambiguity.*`, `decision.ac`, `decision.draft` → `product_owner`; `decision.review.*` → 4 specialist seats (`developer` [`triage-defect`], `tester` [`triage-defect`], `pentester` [`assess-vulnerability`], `devops` [`diagnose-incident`]), each selecting from its own Settings model list; `split.decompose` → 5-role triage team drafts & votes (Lawh D-1 Option A decided: `developer` drafts 2–8 ordered children; `product_owner`, `tester`, `pentester`, `devops` review & vote on their own model lists, majority ≤2 rounds; `orchestrator` decides on tie or no agreement).
2. **Separate review operation from `Role::Reviewer` (`brain_exec.rs:613`):** Add explicit review-operation metadata (`review_vote` / `output_schema`) on `StepDirective` so `DaemonExecutor` extracts `review_approved` votes on any specialist role turn, not only `Role::Reviewer`.
3. **Preserve `executed_role` across the real serialization path (`brain_exec.rs`, `brain_exec/triage.rs`, `tamma-brain-client`, `tamma-brain-protocol`, `BrainCellDtos.cs`, `DesktopTriagePolicy.cs:134-151`):** Add `"decision.review.pentester"` (keeping `"decision.review.security"` only as legacy alias) and propagate `executed_role` end-to-end through Desktop's receipt builders, typed `StepReceipt` on client/gateway/Brain, and Elsa's `DesktopTriagePolicy.ReceiptJsonFor` (`DesktopTriagePolicy.cs:134-151`), in addition to `ALLOWED_RECEIPT_FIELDS`.
4. **Local `adl.triage` (`tamma-workflows/src/engine.rs:679-684`, `role_prompts.rs`):** Run strictly under `"orchestrator"` ("Local, triage should be to orch") and remove `"triager"`.

## Evidence & Contract Test (`CT-3`)

| Job / Seam | Measurable result | Failure case |
|---|---|---|
| Full `desktop-triage` panel & roles | 3–1 approve writes decided labels; 2–2 reject loops to `decision.draft` revise (≤2 rounds, else `tamma:needs-human`); malformed vote returns `needs_revision` and retries cleanly; each seat's `executed_role` comes from `run_turn_streaming` → `run_turn_inner` admission | Specialist vote ignored (`brain_exec.rs:613` regression), any stage running as `planner`/`reviewer`, or tally corrupted by failed vote |
| End-to-end `executed_role` serialization | `decision.review.pentester` accepted; end-to-end Desktop receipt builder → gateway → Brain typed `StepReceipt` → Elsa `DesktopTriagePolicy.ReceiptJsonFor` preserves `executed_role` on AI turns and omits (`None`) on bookkeeping steps (plus `ALLOWED_RECEIPT_FIELDS`) | Any hop (including `ReceiptJsonFor`) dropping `executed_role` or rejecting `pentester` stage |
| Local `adl.triage` | Runs end-to-end under `orchestrator` (`executed_role: Some(Orchestrator)`) and writes valid `tamma:` labels | Any reference to `"triager"` in engine, prompts, or events |

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md)
