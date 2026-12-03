---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Do one task that needs real user data, using approved, short-lived access.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` gives the reason (`reason`), what you may touch (`scope`), the mode (`mode`: `read-only` or `write`) and the time limit (`durationMinutes`). A person approved this access for that reason and scope only.

Get access through the path this project already uses for scoped, short-lived access: its broker, database proxy or cloud session manager. Choose it from the project; do not set up a new one.

Before you open access, check that the project has all of these:
- `access-path`: an access path that issues short-lived, scoped access, so no long-lived key is handed to you;
- `audit-log`: audit logging that records every query;
- `least-privilege`: an account limited to the scope;
- `backup`, in `write` mode only: a recent, restorable backup of the data you will change.

If any is missing, do not open access and do not work around it. Report what is missing.

While you have access:
- Stay within the plan's `durationMinutes` and its `mode`. In `read-only` mode, run only queries that change nothing.
- Take credentials only from the runner's configured secrets. Do not print, copy or store a key, token or password.
- Stay inside the scope. Copy no row, value or other user data into the report, the repository, the logs or a file. Report counts only.
- Revoke the access when you are done, and check that it is closed.

Write the result to `.tamma/report.json` as one JSON object and nothing else:
```json
{
  "session": "opened",
  "closed": true,
  "mode": "read-only",
  "queries": 3,
  "rows": 12,
  "missing": [],
  "summary": "the outcome, without user data"
}
```
Field rules, which the report is read against:
- `session` is `opened` or `not-opened`.
- `closed` is a boolean, and a report of an opened session is unreadable without it. It is `true` only when you closed the access and saw that it was closed.
- `mode` is the mode you worked in: `read-only` or `write`.
- `queries` and `rows` are counts you observed, as whole numbers.
- `missing` uses only these ids: `access-path`, `audit-log`, `least-privilege`, `backup`. It is `[]` when the session was opened.
- `summary` says what you found or did. It holds no user data and no secrets.

When you did not open access, report `"session": "not-opened"`, `"closed": false`, zero counts, and the missing practices in `missing`.
