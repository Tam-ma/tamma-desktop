# Story D15-15: Database Operations, Profiling, Health, Restore Drills & Access

**Wave:** 3 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`data-model-design` (Lite/Full):** Schema + expand/contract migration strategy (`architect`, skill `database`) → `schema-review` (`reviewer`, `developer`) → human accept → feeds `db`.
2. **`db` (Full — Desktop cell + starters):** Existing `read`/`data-fix`/`migration` + new `rollback`, `backfill` (batched/resumable), and `seed` kinds; enforces backup <24h on staging/prod and `dry_run_rows == applied_rows`.
3. **`db-profile`, `db-health`, `restore-drill` (Full):** Slow queries + `EXPLAIN` (ANALYZE off-prod) + N+1 → `db(migration)` + plan cost/ms delta (`db-profile`); scheduled pool/locks/bloat/replication/integrity/grants/backups (`db-health`); scratch backup restore + row counts + measured RTO (`restore-drill`).
4. **`add-logging`, `server-access`, `user-data-access` (Full):** Wire starters from `debug`/orchestrator, enforce human gates, `pentester` secret/PII audit, and counts-only enforcement.

## Evidence & Contract Test

- **Measurable result:** `db` emits `db_proof` with `dry_run_rows == applied_rows` and valid `backup_age_h`; `db-profile` proves plan cost & ms drop; `restore-drill` records real RTO and tears down scratch DB; `add-logging` proves emitted log test + 0 secrets.
- **Failure cases:** Row-count mismatch on `db` write aborts commit; missing/stale backup on staging/prod blocks write; `EXPLAIN ANALYZE` attempted on prod fails closed; raw PII returned by `user-data-access` fails redaction check.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-14](../story-D15-14/D15-14-perf-load-and-ci-gate.md) · Lawh decision **D-4**
