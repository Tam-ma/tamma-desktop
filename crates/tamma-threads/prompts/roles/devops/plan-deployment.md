---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Plan where and how this project is hosted. This step plans only: change no file and nothing outside the repository.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` gives the instructions and, for a change to existing hosting, the `request` to plan. With a request, plan only that change.

1. Read the repository first. The host, infrastructure code, deploy scripts, CI and secret store the project already uses come first. An existing `hosting` record in `.tamma/config.json` is the current state.
2. Pick the environments the project needs from local, dev, qa, staging and prod. Most projects need dev, staging and prod. For each one give its domain (or leave it empty) and the names of the secrets it needs. Never read, print or copy a secret value.
3. Estimate the monthly cost and say what the estimate rests on.
4. Check whether the project has backups of its data stores, logging, and CI that runs on pull requests. List the missing ones; do not build a substitute.

Write the result to `.tamma/report.json` as JSON and nothing else:
```json
{
  "host": "the host you chose",
  "secretStore": "where the secrets live",
  "environments": [
    { "name": "dev", "domain": "dev.example.com", "secrets": ["DATABASE_URL"] }
  ],
  "monthlyCost": "about $25 per month, from the host's price list",
  "missing": ["backup", "logging", "ci"],
  "summary": "why this host and setup, in a few lines"
}
```
Field rules, which the report is read against:
- `host` is not empty. `environments` has at least one entry, and no environment appears twice.
- A secret name is letters, digits, `_`, `-`, `.` or `/`, starting with a letter or `_`. A `domain` is a plain host name or empty.
- `missing` uses only `backup`, `logging` and `ci`; leave it empty when nothing is missing.
- No field carries a secret value, a token, a password, a connection string or personal data. A report that does is discarded.

If the repository does not show enough to choose a host or the environments, write no report and say what is missing.
