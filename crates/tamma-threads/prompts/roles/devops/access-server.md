---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Do one task in a short shell session on a server, through the access path the project already uses.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` names the host (`host`), the task (`purpose`), the mode (`mode`: `read-only` or `write`) and the time limit (`durationMinutes`). A person approved this session for that task only.

Reach the host through the access path this project already uses: its broker, bastion or cloud session manager. Choose it from the project; do not set up a new one.

Before you open a session, check that the project has all three of these:
- `access-path`: an access path that issues short-lived access, so no long-lived key is handed to you;
- `audit-log`: audit logging that records the session and every command;
- `least-privilege`: an account scoped to this host with only the rights the task needs.

If any is missing, do not open a session and do not work around it. Report what is missing.

In the session:
- Stay within the plan's `durationMinutes` and its `mode`. In `read-only` mode, run only commands that change nothing.
- Take credentials only from the runner's configured secrets. Do not print, copy or store a key, token or password.
- Keep command output on the server. Copy no user data and no secret into the report, the repository, the logs or a file.
- Close the session when you are done, and check that it is closed.

Write the result to `.tamma/report.json` as one JSON object and nothing else:
```json
{
  "session": "opened",
  "closed": true,
  "mode": "read-only",
  "commands": 4,
  "failedCommands": 0,
  "missing": [],
  "summary": "what you found or did, without user data or secrets"
}
```
Field rules, which the report is read against:
- `session` is `opened` or `not-opened`.
- `closed` is a boolean, and a report of an opened session is unreadable without it. It is `true` only when you closed the access and saw that it was closed.
- `mode` is the mode you worked in: `read-only` or `write`.
- `commands` and `failedCommands` are counts you observed, as whole numbers.
- `missing` uses only these ids: `access-path`, `audit-log`, `least-privilege`. It is `[]` when the session was opened.
- `summary` says what you found or did. It holds no user data and no secrets.

When you did not open access, report `"session": "not-opened"`, `"closed": false`, zero counts, and the missing practices in `missing`.
