# Story D15-5: Skills Attachment, `status-answer` Routing & Unconditional Removal of Jev Model Sizing

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Skills attachment:** Add optional `skill: Option<String>` to `ExactCall::ProviderTurn` and Local `StageDef`, loading `prompts/skills/<skill>.md` + output schema while keeping model lookup strictly on `role`. Ignore `ModelTier` for model selection on v3.
2. **Unconditional removal of Jev P3 model sizing (Owner Rule 3 — already decided):** Delete `crates/tamma-providers/src/hub/model_size.rs` model-pair selection completely so Jev never picks or swaps a model on any tier.
3. **Flow-only routing signals & mandatory `status-answer` rule:** Send closed `TaskSignals` (`intent_class`, `issue_kind`, `cause_unknown`, `repo_size_bucket`, `touches_ui`, `touches_infra`, `touches_auth_or_data`, `cross_service`) in `ClientStartFacts` to Brain's `BrainCellWorkflowRouter` (Full, feeding D14-2) and Local/Lite flow routers. Enforce the mandatory Orchestrator flow-selection rule (`D15-26`): **any status-shaped question** (*"is X done?"*, *"what's waiting on me?"*, *"did we decide Y?"*, *"why did the run stop?"*) routes unconditionally to `status-answer`, never a direct answer.

## Evidence & Contract Test (`CT-5`)

| Deliverable | Measurable result | Failure case |
|---|---|---|
| Skill loading | `(architect, "network-architecture")` loads skill prompt/schema while `run_turn_streaming` → `run_turn_inner` selects from `architect`'s D13 model order | Unregistered `skill` silently ignored or adding extra Settings role |
| Jev P3 removal (`CT-5`) | Simple vs. complex `TaskSignals` choose distinct flows while both admit strictly the #1 available model in the step role's D13 order | Any code path selecting `small`/`large` model pair by task size/complexity |

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D13 ([PR #855](https://github.com/Tam-ma/tamma-desktop/pull/855)) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)) · [D15-26](../story-D15-26/D15-26-status-answer-and-right-pane-overview.md)
