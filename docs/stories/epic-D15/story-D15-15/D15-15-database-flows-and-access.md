# Story D15-15: Database Operations, Profiling, Health, Restore Drills & Access

**Wave:** 3 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`data-model-design` (Lite/Full):** Schema + expand/contract migration strategy (`dba`, `architect`) → `schema-review` (`reviewer`, `developer`) → human accept → feeds `db`.
2. **`db` (Full, `dba` role — Desktop cell + starters):** Existing `read`/`data-fix`/`migration` + new `rollback`, `backfill` (batched/resumable), and `seed` kinds; enforces backup <24h on staging/prod and `dry_run_rows == applied_rows`.
3. **`db-profile`, `db-health`, `restore-drill` (Full, `dba` role — decided D-4):** Slow queries + `EXPLAIN` (ANALYZE off-prod) + N+1 → `db(migration)` + plan cost/ms delta (`db-profile`); scheduled pool/locks/bloat/replication/integrity/grants/backups (`db-health`); scratch backup restore + row counts + measured RTO (`restore-drill`).
4. **`add-logging`, `server-access`, `user-data-access` (Full):** Wire starters from `debug`/orchestrator, enforce human gates, `pentester` secret/PII audit, and counts-only enforcement.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `data-model-design` | Accepted schema + expand/contract migration strategy doc reviewed by `reviewer` + `developer` | Missing rollback/compat plan or skipping schema review |
| `db` | `db_proof` confirms `backup_age_h < 24` (staging/prod), `dry_run_rows == applied_rows`, up/down round-trip pass | Row-count mismatch committing write, or stale/missing backup on staging/prod |
| `db-profile` | `perf_delta` confirms plan cost, mean ms, and query-per-request count drop after `db(migration)` | Running `EXPLAIN ANALYZE` on prod or merging index with no cost/latency gain |
| `db-health` | Numeric readings recorded for pool waits, locks/deadlocks, bloat %, repl lag s, integrity violations, excess grants, backup age; breaches file issues | Silent green when a threshold breaches or skipping `pentester` grant audit |
| `restore-drill` | Scratch restore succeeds, integrity & row counts within tolerance, real `rto_s` recorded, scratch DB torn down | Leaving scratch DB running or reporting pass with integrity/row-count failure |
| `add-logging` | Emitted-line test passes (`tester`) + 0 secrets/PII (`pentester`) | Logging raw secret/PII or merging without emitted-line test |
| `server-access` | Human approval recorded, session opened & closed within time cap, audit summary persisted | Opening shell without approval or exceeding requested duration/scope |
| `user-data-access` | Human approval recorded + aggregate counts only returned after redaction check | Returning raw user rows/PII or skipping break-glass approval |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-14](../story-D15-14/D15-14-perf-load-and-ci-gate.md)
