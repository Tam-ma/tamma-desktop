# Story D15-25: Owner One-by-One Flow Review & Lawh Sign-Off (120 Jobs)

**Wave:** 7 (Owner Review Gate) · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`, `tamma-brain`

The review tool, run traces and status file live in the internal `Tam-ma/flows` repo, because they contain flow definitions. They never go in this public repo.

## Behaviour

1. **One Lawh review item per job (`tools/flow_review.py` in `Tam-ma/flows`):** Reads `schemas/flow-catalog.v1.json` + captured real run traces and publishes **120 Lawh page sections**—strictly one section per job (never split per tier). Multi-tier jobs display Local, Lite, and Full **side by side**, showing steps, role (`+ skill`) per step, triggers, gates, **action keys & shipped levels** (*"part of reviewing flows and roles for all tiers, actions need to be considered for these flows and roles"*), ending outcomes, what each higher tier adds, and **a real run trace for every tier version**, per-flow tier placement confirmation (`tier-split`), and **Approve** / **Request changes** controls. Runs once each job has real run evidence; does not hold earlier implementation waves.
2. **Per-job Done vs. Epic Exit (`review/status.yaml` in `Tam-ma/flows`):**
   - **Per-job Done:** An individual job counts as **done** the moment its own Lawh item is approved (covering all of its tier versions).
   - **Epic D15 Exit:** Epic D15 closes once all 120 jobs record `approved` in Lawh.

## Evidence & Contract Test

| Deliverable | Measurable result | Failure case |
|---|---|---|
| `tools/flow_review.py` in `Tam-ma/flows` | Publishes 1-to-1 **120 Lawh sections** (never split per tier), each carrying real run traces for every tier assigned to that job in `flow-catalog.v1.json` (baseline: 17×3 + 23×2 + 80×1 = 177 real traces) | Splitting a multi-tier job into separate tier review items or attaching synthetic/mocked traces |
| `review/status.yaml` per-job Done | Approving 1 job in Lawh immediately flips that job's status to `done` (covering all its tier versions) independently of the other 119 | Blocking an individual job's `done` state until all 120 are approved |
| Epic D15 exit gate | Epic D15 closes only when all 120 jobs record `approved` in Lawh with valid `executed_role` and terminal end states | Marking Epic D15 closed while any job is `pending` or `changes_requested` |

## Dependencies

- Each job's Lawh review item unlocks as soon as its implementing story ([D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md)–[D15-24](../story-D15-24/D15-24-scrum-and-project-management.md), [D15-26](../story-D15-26/D15-26-status-answer-and-right-pane-overview.md)) lands; Epic D15 exits once all 120 are approved.
