# Story D15-5: Skills Attachment & Unconditional Removal of Jev Model Sizing

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Skills attachment:** Add optional `skill: Option<String>` to `ExactCall::ProviderTurn` and Local `StageDef`, loading `prompts/skills/<skill>.md` + output schema while keeping model lookup strictly on `role`. Ignore `ModelTier` for model selection on v3.
2. **Unconditional removal of Jev P3 model sizing (Owner Rule 3 — already decided):** Delete `crates/tamma-providers/src/hub/model_size.rs` model-pair selection completely so Jev never picks or swaps a model on any tier.
3. **Flow-only routing signals:** Send closed `TaskSignals` (`intent_class`, `issue_kind`, `cause_unknown`, `repo_size_bucket`, `touches_ui`, `touches_infra`, `touches_auth_or_data`, `cross_service`) in `ClientStartFacts` to Brain's `BrainCellWorkflowRouter` (Full, feeding D14-2) and Local/Lite flow routers.

## Evidence & Contract Test (`CT-5`)

- **Measurable result:** Simple vs. complex `TaskSignals` route to different flows/variants while every AI turn selects strictly the #1 available model in its canonical role's D13 `ModelRoutingConfig`. Skill turns (`architect` + `network-architecture`) load the skill prompt while using `architect`'s model order.
- **Failure cases:** Any code path swapping a role's model based on complexity/size or rejecting a registered `skill` fails `CT-5`.

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D13 ([PR #855](https://github.com/Tam-ma/tamma-desktop/pull/855)) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)) · Lawh decisions **D-2..D-6**
