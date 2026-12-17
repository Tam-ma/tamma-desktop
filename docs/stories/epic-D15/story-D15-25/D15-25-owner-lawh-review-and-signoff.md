# Story D15-25: Owner One-by-One Flow Review & Lawh Sign-Off (All 119 Jobs)

**Wave:** 7 (Final Owner Review Gate — Definition of Done) · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`, `tamma-brain`

## User Story

As the **owner of Tamma**,  
I want to review every built job one at a time in Lawh—with all of its tier versions (Local, Lite, Full) shown side by side alongside real run evidence—and approve or request changes before any flow counts as done,  
So that nothing ships silently without verified end-to-end proof on every tier.

## Scope

- **Side-by-side Lawh review publisher (`Tam-ma/tamma-desktop` `scripts/flow-review-publish`):**
  - Reads `schemas/flow-catalog.v1.json` + captured real run traces (Local, Lite, Full) and publishes **119 Lawh page sections**—strictly **one review item per job** (never split into separate items per tier).
  - For every job that exists on multiple tiers (all 16 Local jobs on Local/Lite/Full; all 23 Lite-added jobs on Lite/Full), the single Lawh item displays all tier versions **side by side**:
    - Steps and exact role (`+ skill`) per step
    - Triggers, gates, and ending outcomes
    - What each higher tier adds (Local → Lite → Full)
    - **Real run evidence for each tier version** (run ID, environment/commit, actual executed step trace with `executed_role`, real gates triggered, final end state, and computed proof-of-done metrics)
  - Each section exposes Lawh **Approve** (covering all tier versions of that job) and **Request changes** controls.
- **Approval ledger (`docs/stories/epic-D15/review-status.yaml`):**
  - Tracks every one of the 119 jobs (`pending | changes_requested | approved`, with Lawh decision ID, timestamp, and evidence trace hashes).
  - A job (and Epic D15 overall) is marked **done** only when all 119 Lawh items record `approved`.

## Acceptance Criteria

1. Exactly **119 Lawh review items** exist—one per catalog job—with zero multi-tier jobs split across separate items.
2. Every review item includes real run evidence for **every** tier version the job supports (16 jobs with Local + Lite + Full runs; 23 jobs with Lite + Full runs; 80 jobs with Full runs = 174 real run traces total).
3. Each trace shows real `executed_role` values, real triggers/gates/end states, and computed proof of done (no synthetic or mocked evidence).
4. Approving an item in Lawh marks all tier versions of that job as `approved`; requesting changes keeps the job open until fixed, re-run, and re-published with fresh evidence.

## Contract Test

- **`wave7_lawh_review_completeness_contract` (all 3 repos):** Verifies `review-status.yaml` has a 1-to-1 entry for every job in `flow-catalog.v1.json` (119 entries), verifies every multi-tier job publishes all its tier versions in a single Lawh section, verifies every tier version links to a valid real run trace whose `executed_role` and terminal end state pass `CT-3`/`CT-4`, and fails the Epic D15 release check if any job is not `approved` in Lawh.

## Dependencies

- All prior waves ([D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md) through [D15-24](../story-D15-24/D15-24-scrum-and-project-management.md))
