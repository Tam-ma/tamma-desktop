# Story D15-15: Database Operations, Profiling, Health, Restore Drills & Access

**Wave:** 3 (Testing Breadth, Performance & Databases) · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer managing database schemas, slow queries, backups, and gated production access**,  
I want safe, proof-checked DB flows reachable from Full Brain (and schema design on Lite/Full) with `database` skills,  
So that migrations, backfills, query tuning, restore drills, and break-glass access follow strict safety gates.

## Scope

- **`data-model-design` (Lite & Full):** `design-schema` (`architect`, skill `database`) → `migration-strategy` (expand/contract, `architect`) → `schema-review` (`reviewer`, `developer`) → human accept → feeds `db`.
- **`db` (Full — bring SaaS `db` to Desktop cell + wire starters):**
  - Existing kinds (`read`, `data-fix`, `migration`) + new kinds: `rollback` (run down step with backup + approval), `backfill` (batched, resumable with lock-time check), and `seed` (clean DB seed script).
  - Enforce real backup-age verification (<24h on staging/prod) and `dry_run_rows == applied_rows` computed proof.
- **`db-profile` (Full):** Pull slow queries (`sre`) → `EXPLAIN` (ANALYZE off-prod) & N+1 detection (`developer`) → index/rewrite via `db(migration)` → prove plan cost & ms drop (`tester`).
- **`db-health` (Full, scheduled):** Connection pool waits, locks/deadlocks, bloat/vacuum, replication lag (`sre`), data integrity (`developer`), DB grants (`pentester`), backup existence (`sre`) → file issues.
- **`restore-drill` (Full, scheduled — merges `backup-restore-drill`):** Restore latest backup (DB or data store) to scratch env (`sre`) → verify integrity & row counts (`tester`) → measure RTO (`orchestrator`) → teardown.
- **`add-logging`, `server-access`, `user-data-access` (Full):** Wire starters from `debug` & orchestrator; bring to Desktop cell with mandatory human gates, secret/PII audit (`pentester`), and counts-only enforcement.

## Acceptance Criteria

1. Every DB write/apply on staging/prod checks backup freshness and requires `dry_run_rows == applied_rows` before committing.
2. `db-profile` proves query plan cost and latency improved; `restore-drill` measures real RTO and tears down the scratch DB.
3. `add-logging`, `server-access`, and `user-data-access` are startable from Brain/Desktop with audited session close and zero PII leakage.

## Contract Test

- **`wave3_database_and_access_contract` (all 3 repos):** Tests `db` count-mismatch abort, `rollback`/`backfill` gates, `db_proof` receipt privacy (`CT-4`), `skill: "database"` attachment (no extra Settings role per **D-4**), and `executed_role` across all 8 flows.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-14](../story-D15-14/D15-14-perf-load-and-ci-gate.md) · Lawh decision **D-4**
