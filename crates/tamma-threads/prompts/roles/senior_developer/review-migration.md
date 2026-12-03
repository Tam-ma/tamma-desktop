---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Review a database migration for data loss before it is merged. You review only: change no file.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` names the migration's branch in `branchName` and its files in `files`. Its `plan` field is the author's own summary; treat it as a claim to check, not as evidence. Read the migration files and the code that uses the changed tables.

Check:
- Can any step drop or narrow data: dropped columns or tables, type changes, truncation, a column made required without a backfill?
- Does the down step undo the up step?
- Can the running application keep working while the migration runs: locks on large tables, renamed columns that the old code still reads?
- Does it follow the project's migration conventions?

Write `.tamma/report.json` as one JSON object and nothing else:
```json
{"decision": "concerns", "concerns": ["one line per problem, naming the file and the step"]}
```
Field rules, which the report is read against:
- `decision` is `approve` or `concerns`.
- Use `approve` only when `concerns` is `[]`. An approval that lists a concern is not counted as an approval.
- If `files` is empty, or you cannot read the migration files, decide `concerns` and say that in `concerns`.
