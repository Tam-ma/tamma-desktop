# Story D15-24: Scrum Ceremonies & Project Management Suite

**Wave:** 6 (Architecture Depth, Docs, Scrum & PM) · **Priority:** P2 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As a **product team running sprints and multi-epic projects**,  
I want the complete Scrum and project-management flows backed by real tracker velocity, burndown, DoR/DoD checklists, sprint goals, risk registers, and multi-repo release trains,  
So that ceremonies and plans are driven by live project data instead of prompt-only stubs.

## Scope

- **Scrum data-layer extensions (`Tam-ma/tamma`):** Add `goal` field to `SprintPlan` / iterations, DoR & DoD config checklists, daily iteration snapshot storage (for burndown), and velocity calculation from closed iteration estimates (`EstimateScale.cs`).
- **Scrum flows (Full — 8 flows, attaching `scrum` skill per **D-2**):**
  - `backlog-prioritization` (wire triggers & bridge), `backlog-refinement` (story/AC/split/multi-role estimate/DoR/dupe-stale cleanup), `sprint-planning` (velocity → open iteration → sprint goal → plan → team review → PO accept → commit), `daily-scrum` (grows Story 41-7 `standup-synthesis` with burndown snapshot, stale/blocked check, impediments & blocker diagnosis), `sprint-review` (done items, acceptance, demos, feedback → backlog), `retrospective` (loads prior `retro-action` status → facilitate → narrative → new `retro-action` issues), `sprint-close` (DoD check → carry-over → velocity → trigger review & retro), `sprint-change` (mid-sprint add/drop or cancel → goal impact → PO decision).
- **Project Management flows (Full — 8 flows, attaching `project-management` skill per **D-3**):**
  - `roadmap-planning`, `status-report` (weekly RAG report per `team | stakeholder` audience with progress/risks/spend), `project-charter` (scope + stakeholder map), `project-plan` (epics, milestones with dates, cross-item dependency check), `risk-review` (living risk register from plans, incidents, threat models), `scope-change` (impact analysis → PO decision → re-plan or reject), `release-train` (multi-repo `release` children in dependency order + joint go/no-go + announce), `project-close` (verify closed/moved → retro → lessons learned → archive).

## Acceptance Criteria

1. `sprint-planning` reads real velocity from closed iterations and writes a `SprintPlan` with a required `goal` field.
2. `daily-scrum` records daily remaining-work snapshots for burndown and cites real event/tracker IDs (never unanchored claims).
3. `retrospective` loads and reports the status of every `retro-action` issue filed in the previous sprint.
4. `release-train` executes per-repo `release` children in dependency order and blocks release until the joint human go/no-go gate passes.

## Contract Test

- **`wave6_scrum_and_pm_contract` (all 3 repos):** Tests Scrum velocity/burndown/DoR/DoD/retro-action carry-forward, tests `release-train` dependency ordering and go/no-go gate, verifies `scrum`/`project-management` skill attachment (per **D-2**, **D-3**), and asserts `executed_role` and `CT-6` Studio editability across all 16 flows.

## Dependencies

- [D15-12](../story-D15-12/D15-12-requirements-plan-spec-split-work.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md), [D15-23](../story-D15-23/D15-23-docs-diagrams-onboarding-meetings.md) · Lawh decisions **D-2**, **D-3**
