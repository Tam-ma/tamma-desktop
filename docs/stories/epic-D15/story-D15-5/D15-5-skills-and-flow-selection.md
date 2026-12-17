# Story D15-5: Skills Attachment & Flow Selection (Retire Model Sizing)

**Wave:** 1 (Shared Base) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Tamma user**,  
I want specialized engineering guidance (network, cloud, TOGAF, design principles, DB, Scrum) attached as skills to the 12 roles and Jev/orchestrator to choose the right FLOW—never override my role's model order,  
So that Settings stays simple and my model choices are always respected.

## Scope

- **Protocol & Runtime (`tamma-brain-protocol`, `tamma-brain-client`, `Tamma.ElsaServer/BrainCellDtos.cs`, `tamma-workflows`):**
  - Add optional `skill: Option<String>` to `ExactCall::ProviderTurn` and Local `StageDef`.
  - Resolve skill prompts, checklists, and output schemas from `prompts/skills/<skill>.md` without creating extra Settings roles.
  - Deprecate `ModelTier` for model selection on v3 directives (ignored by Desktop; kept optional only for v1/v2 wire compatibility).
- **Retire Jev P3 model sizing (`tamma-desktop`: `crates/tamma-providers/src/hub/model_size.rs`, `crates/tamma-decide/src/decision/forks.rs`):**
  - Remove `hub/model_size.rs` model-pair switching completely (Owner Rule 3, **D-7**).
  - Add closed `TaskSignals` (`intent_class`, `issue_kind`, `cause_unknown`, `repo_size_bucket`, `touches_ui`, `touches_infra`, `touches_auth_or_data`, `cross_service`) to `ClientStartFacts` and wire `WorkflowFork::FlowSelection` into `BrainCellWorkflowRouter` (feeding D14-2) and the Local/Lite routers.

## Acceptance Criteria

1. Steps can specify `(role, skill)` so `architect` runs `network-architecture`, `cloud-architecture`, `enterprise-architecture`, and `design-principles` using the `architect` Settings model list.
2. Jev never selects or swaps a model; `hub/model_size.rs` model switching is removed.
3. Complex vs. simple tasks route to different flows/variants via `BrainCellWorkflowRouter` (Full) and Local/Lite routers while every step still uses its role's top available model from D13 `ModelRoutingConfig`.

## Contract Test

- **`CT-5` (`flow_choice_never_picks_model_contract`):** Feeds simple and complex `TaskSignals` through Jev + `BrainCellWorkflowRouter`; asserts distinct flows/variants are selected while `ProviderHub::select` picks strictly the #1 available model in the step role's D13 `ModelRoutingConfig` (never a `small`/`large` override).

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D13 · D14-2 · Lawh decisions **D-2..D-7**
