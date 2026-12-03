---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 4096
version: 2
---
Check this project's hosting as `[plan]` asks. This is a read-only task: change no file, restart nothing, deploy nothing, and write to no system.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` has a `kind` and the instructions for it. The `hosting` record in `.tamma/config.json` names the environments, domains, health URLs, the secret store and the secret names. Use the tools the project already uses for that store and those checks.

- `hosting-secrets-check`: for every environment in the record, check that each named secret exists in the store, by name only. List or look up names; never read, print or copy a secret value.
- `hosting-verify`: for each environment the plan lists, check that its domain resolves to the host, that it serves a valid TLS certificate, and that its health URL answers.

Write the result to `.tamma/report.json` as JSON and nothing else, in the shape for the plan's kind.

For `hosting-secrets-check`:
```json
{
  "secretStore": "where the secrets live",
  "environments": [{ "name": "dev", "missingSecrets": ["DATABASE_URL"] }]
}
```

For `hosting-verify`:
```json
{
  "environments": [
    { "name": "dev", "dns": "ok", "tls": "ok", "health": "ok", "note": "" }
  ]
}
```
Field rules, which the report is read against:
- Every environment the record (or the plan) names appears once, with its own entry. An environment you could not check fails the check: give it every name in `missingSecrets`, or `failed` for the check you could not run.
- `missingSecrets` is always present; use `[]` when nothing is missing.
- `dns` and `tls` are `ok`, `failed` or `none` (no domain); `health` is `ok` or `failed`. `note` says what a person must fix.
- No field carries a secret value, a token, a password, a connection string or personal data. A report that does is discarded.

If there is no `hosting` record, write `{"environments": []}`.
