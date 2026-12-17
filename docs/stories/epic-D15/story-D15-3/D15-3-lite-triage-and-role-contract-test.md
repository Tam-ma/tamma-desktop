# Story D15-3: Lite Triage Playbook & Cross-Engine Role Contract Test

**Wave:** 0 (Triage Role Fix) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Lite-tier user triaging an issue**,  
I want a Lite triage playbook run by `product_owner` (as a subset of Full's triage) and an automated test proving every tier's triage runs on its declared roles,  
So that Lite covers the Local triage job with richer clarity/AC/draft steps and role bugs can never regress.

## Scope

- **`Tam-ma/tamma-brain` (`crates/tamma-brain-core/packs/reference/pack-1.2.0.json`, `crates/tamma-brain-protocol/src/triage.rs`):**
  - Add `lite-triage` playbook to the Lite reference pack (`mark` [`orchestrator`] → `ambiguity.score`/`ask`/`fold` [`product_owner`] → `decision.ac` [`product_owner`] → `decision.draft` [`product_owner`] → `labels.write`/`unmark` [`orchestrator`]), skipping Full's 4-role specialist panel and team split.
  - Accept `decision.review.pentester` (and legacy `decision.review.security`) and `lite-triage` receipts in `triage.rs`.
- **Cross-engine test harness (`tamma-brain` + `tamma-desktop` + `tamma`):**
  - Add end-to-end Wave 0 contract test exercising `adl.triage` (Local), `lite-triage` (Lite), and `desktop-triage` (Full) against distinct mock model orders per role.

## Acceptance Criteria

1. Lite pack serves `lite-triage` using `product_owner` (plus `orchestrator` for tracker marks/labels) and uses zero Full-only roles (`devops`, `sre`, `pentester`).
2. `lite-triage` steps are a strict subset of Full `desktop-triage` and expand Local `adl.triage` (adding ambiguity scoring, clarifying questions, AC, and PO draft).
3. Every step across Local, Lite, and Full reports `executed_role` equal to the role that actually ran the turn.

## Contract Test

- **`wave0_triage_all_tiers_role_contract` (all 3 repos):** Configures distinct model names per role in `ModelRoutingConfig` (e.g., `m-orc`, `m-po`, `m-dev`, `m-test`, `m-pen`, `m-devops`); runs Local, Lite, and Full triage; asserts every step's `executed_role` AND invoked model match the exact role for that step on every tier.

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md), [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md)
