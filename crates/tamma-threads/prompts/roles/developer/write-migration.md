---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 16384
version: 2
---
Write the database migration that the plan below asks for, with its down step, and test it on a throwaway database.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` gives the change in `request`. When it has a `previousProblem`, an earlier attempt failed or a review sent it back: fix that problem first.

1. Plan the change: what changes, in what order, and whether any step can lose data. The running application keeps working while the migration runs, so add before you remove, and backfill before you make a column required.
2. Write the migration with the migration tool and folder the project already uses. Write both the up step and the down step. Do not write schema changes outside the migration tool.
3. Test it on a throwaway database that you start yourself, for example a container or the project's test database setup. Apply up, then down, then up again. Do not test against a shared database. If you cannot start a throwaway database, report `roundTrip` as `fail` and say so in `detail`.

Do not commit or push; the runner does that.

Write `.tamma/report.json` as one JSON object and nothing else:
```json
{
  "plan": "two or three sentences: what changes and in what order",
  "files": ["path/of/each/migration/file"],
  "roundTrip": "pass",
  "dataLoss": false,
  "detail": ""
}
```
Field rules, which the report is read against:
- `roundTrip` is `pass` or `fail`. It is `pass` only when you ran up, down and up again and all three succeeded.
- `files` lists every migration file you wrote. It is not empty when `roundTrip` is `pass`.
- `dataLoss` is a boolean. It is `true` when any step drops data or narrows it: a dropped column or table, a shorter or stricter type, a truncation. A report without `dataLoss` is read as `true`.
- `detail` says what failed when `roundTrip` is `fail`; otherwise it is `""`.
