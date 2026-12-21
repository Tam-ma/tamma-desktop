---
schema: 1
kind: pr
pr: 1054
title: Add flow decision and action keys plus git.history.rewrite to action matrix v2
date: 2026-12-21
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added 21 new governance keys (11 decisions, 9 world-changing actions including `db.drop.scratch`, and `git.history.rewrite` at level `101`) to `crates/tamma-decide/src/matrix/action-matrix-v2.toml` (matrix version `5`, 369 actions total, 76 always-ask), wired 3 legacy keys (`release.publish`, `iac.state.apply`, `resilience.env_gate`) as aliases on `git.release.publish`, `infra.apply`, and `cloud.resource.restart.nonprod`, added plain-English labels in `crates/tamma-workflows/src/governance_labels.rs`, regenerated `crates/tamma-workflows/flows/flow-catalog.v1.json` and `apps/desktop/src/test/fixtures/tutorial-levels.json`, and added regression tests in `crates/tamma-decide/tests/flow_matrix_keys.rs`.

## What we learned
- `crates/tamma-workflows/flows/shared-flow.schema.json` previously matched `stages[].action` with `^[a-z]+(\.[a-z_]+)+$`, which allowed underscores after the first dot but rejected underscores in the first segment (such as `design_principles.confirm` or `shift_handover.ack`). Widening the first segment to `^[a-z][a-z_]*(\.[a-z_]+)+$` lets `flow_check.rs::an_action_no_step_does_is_refused_by_the_check_and_the_loader` verify every non-callable matrix action cleanly.
- `governance_labels.rs` enforces copy-guard banned words (including `rotation`), so `oncall.approve_rotation` uses the plain-English label `"Approve an on-call schedule and escalation policy"`.
- `tamma-decide::matrix::tests::shipped_matrix_loads_and_validates_cleanly` pins matrix version, total action count, always-ask count, and the 8 locked actions; adding actions also requires regenerating both `flow-catalog.v1.json` (`TAMMA_UPDATE_FLOW_CATALOG=1`) and `tutorial-levels.json` (`UPDATE_TUTORIAL_LEVELS=1`).
