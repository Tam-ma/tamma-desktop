---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Reproduce a production failure locally with fake data. Do not fix the bug.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` holds the failing path that was rebuilt from redacted telemetry: the request sequence, the code path and the data shape (types, nulls, sizes, counts).

1. Generate fake data with that shape, as fixtures or a seed script in the project's existing test folders, using the fixture and seeding tools the project already uses. Build the data from the shape only. Copy no value from the evidence: no user data, secrets, tokens, or request and response bodies. Describe a value by its shape (type, length, null or not, count), and keep the redaction markers the source left.
2. Seed the fake data and replay the request sequence locally.

If the plan has a `previousAttempt`, that attempt did not reproduce the failure: change the data shape or the sequence it describes before you try again.

Write the result to `.tamma/report.json` as JSON and nothing else:
```json
{
  "reproduced": true,
  "how": "the fixtures you added and the command that replays the failure"
}
```
`reproduced` is a boolean, and it is `true` only when you ran the replay and saw the failure the plan describes. When it is `false`, say in `how` what you tried and what happened.
