# Story D15-24: Scrum Ceremonies & Project Management Suite

**Wave:** 6 · **Priority:** P2 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **Tracker data layer (`Tam-ma/tamma`):** Add `goal` to `SprintPlan`/iterations, DoR & DoD checklists, daily remaining-work snapshots (burndown), and velocity computed from closed iterations (`EstimateScale.cs`).
2. **8 Scrum flows (Full, `scrum` skill on agent roles `product_owner` + `researcher` + `tech_writer` per **D-2**):** `backlog-prioritization`, `backlog-refinement`, `sprint-planning`, `daily-scrum` (grows Story 41-7 `standup-synthesis`), `sprint-review`, `retrospective`, `sprint-close`, `sprint-change`.
3. **8 PM flows (Full, `project-management` skill on agent roles `product_owner` + `researcher` + `tech_writer` + `architect` per **D-3**):** `roadmap-planning`, `status-report`, `project-charter`, `project-plan`, `risk-review`, `scope-change`, `release-train` (runs `release(prepare)` per repo in dependency order with auto-deploy suppressed on PR merge → **joint human go/no-go gate** → runs `release(publish)` only if approved, 1 deploy/repo), `project-close`.

## Evidence & Contract Test (Final Gates: `CT-1b`, `CT-2`, `CT-6`)

Every one of the 16 jobs asserts a concrete measurable result and failure case:

| Job | Measurable result | Failure case |
|---|---|---|
| `backlog-prioritization` | Every backlog item receives unique rank applied to tracker | Missing item or unaccepted ordering applied |
| `backlog-refinement` | Marked-ready items pass DoR checklist + multi-role estimate | Marking an item ready with missing AC or estimate |
| `sprint-planning` | Committed points ≤ computed velocity + non-empty `goal` + PO accept | Committing over capacity or empty sprint goal |
| `daily-scrum` | Burndown snapshot persisted + 100% digest citations anchored to event IDs | Unanchored claim (`CITATION_UNANCHORED`) or missing snapshot |
| `sprint-review` | Every done item verified accepted + feedback items filed | Including unaccepted item as done |
| `retrospective` | Every prior `retro-action` issue status reported + new actions labelled | Omitting prior retro action follow-up |
| `sprint-close` | DoD verified, carry-over counts equal unfinished items, velocity recorded | Dropping unfinished item without carry-over record |
| `sprint-change` | Goal impact recorded + PO decision gates item move or cancel | Mutating active sprint without PO approval |
| `roadmap-planning` | Milestones linked to goals/epics + panel review + human accept | Publishing unreviewed/unaccepted roadmap |
| `status-report` | RAG status (`red`/`amber`/`green`) computed from variance/risks/spend | Missing RAG reason or wrong audience fields |
| `project-charter` | Scope, non-goals, success measures, stakeholder map + human accept | Missing non-goals or stakeholder map |
| `project-plan` | Acyclic dependency graph (`DependencyGraphCheck`) + dated milestones applied | Circular dependency accepted into tracker |
| `risk-review` | Every risk carries likelihood, impact, owner, mitigation | Unowned risk or missing mitigation |
| `scope-change` | Impact doc + PO decision gates `plan` re-run or recorded rejection | Re-planning without PO decision |
| `release-train` | All repos `release(prepare)` succeed (zero auto-deploy) → joint human go/no-go → `release(publish)` in order (**exactly 1** deploy/repo) | **Go/no-go rejected → asserts `tags == 0`, `releases == 0`, `deploys == 0` across all repos; approved → asserts >1 deploy/repo fails** |
| `project-close` | Zero open/unmoved items + final retro + lessons-learned doc + archived | Archiving while open items remain unmoved |

Also enforces the **final Wave 6 gates**: **`CT-1b`** (`Local (16) < Lite (39) < Full (119)`), **`CT-2`** (exact final `8 / 9 / 12` Settings roles), and **`CT-6`** (all 119 Full workflow definitions Studio-seeded in their intended pools).

## Dependencies

- [D15-12](../story-D15-12/D15-12-requirements-plan-spec-split-work.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md), [D15-23](../story-D15-23/D15-23-docs-diagrams-onboarding-meetings.md) · Lawh decisions **D-2**, **D-3**
