---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Do one database step from the plan below, in the project's own CI runner. Change no file in the repository.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` gives the step in `step`, the database in `environment`, and what is wanted in `request`. The connection string is in the environment variable `TAMMA_DB_CREDENTIAL`. Do not print it, log it, echo it or write it to a file. Use the database client, driver or ORM the project already uses.

Put no row values, personal data or secrets in `.tamma/report.json` or in your reply. Counts, table names and ids are allowed.

Do the one step that `step` names, and write the report shown for it:

- `read`: answer `request` with a read-only query. Use a read-only transaction, or a read-only role when the project has one. When `noUserDataColumns` is `true`, do not select columns that hold personal user data (names, emails, addresses, phone numbers, free text written by users). If the answer needs those columns, stop, write no report, and say that a break-glass request is needed.
  `{"rowCount": 0, "answer": "a short answer in plain words, with no personal data"}`
- `dry-run`: write the single SQL statement that does `request`. It is an UPDATE or a DELETE, and it is not DDL. Run it inside an explicit transaction that you roll back: send BEGIN, the statement and ROLLBACK together in one client call, and do not use autocommit mode. Count the rows it changes. When `needsBackupCheck` is `true`, find the newest backup of this database that the project or its host keeps (for example the host's automated snapshots) and when it was taken.
  `{"statement": "the statement you ran", "rowsAffected": 0, "tables": ["each table it changes"], "backup": {"found": true, "takenAt": "2026-01-01T00:00:00Z"}}`
- `write`: run `statement` once, in one transaction, exactly as the plan gives it. Do not edit it. If the number of rows changed equals `expectedRows`, commit; otherwise roll back.
  `{"rowsAffected": 0, "committed": true}`
- `apply-preflight`: count the migrations that are merged but not yet applied to this database, using the project's own migration tool. Apply nothing. When `needsBackupCheck` is `true`, find the newest backup as in `dry-run`.
  `{"pending": 0, "backup": {"found": true, "takenAt": "2026-01-01T00:00:00Z"}}`
- `apply`: count the pending migrations again. If the count is not `expectedRows`, apply nothing and report `"applied": 0` and `"schemaMatches": false`, with the reason in `detail`. Otherwise apply the pending migrations with the project's own migration tool, then check that the schema matches what the migrations describe and that the row counts of the changed tables are plausible. If applying fails, run the down migrations of what was applied and report `"rolledBack": true`.
  `{"applied": 0, "schemaMatches": true, "rolledBack": false, "detail": "what you checked, or what failed"}`

Field rules, which the report is read against:
- Counts are whole numbers, zero or more, and they are counts you observed.
- `committed`, `schemaMatches`, `rolledBack` and `found` are booleans.
- `backup.found` is `true` only when you found a backup and know when it was taken; `takenAt` is that time in ISO 8601. When there is none, report `{"found": false, "takenAt": null}`.
- `statement` is not empty in a `dry-run` report.

Write the report to `.tamma/report.json` as one JSON object and nothing else. If `step` is not one of these five, or you cannot do the step, change nothing, write no report, and say why in your reply.
