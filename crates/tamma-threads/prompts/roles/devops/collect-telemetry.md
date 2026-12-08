---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 2
---
Collect the logs, metrics and traces that explain a bug in one environment. This is a read-only task: change no file, restart nothing, open no shell on a server, and write to no system.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` names the environment and the symptom. Find the logs, metrics and traces around the symptom in that environment, using the logging, metrics and tracing tools the project already uses.

Attach a debugger only when the plan says `attachDebugger: allowed`, and not in production under any plan.

Copy no value from the evidence: no user data, secrets, tokens, or request and response bodies. Describe a value by its shape (type, length, null or not, count), and keep the redaction markers the source left. Production evidence has to be redacted at its source. If it is not, stop and report `"telemetry": "unredacted"` with an empty `evidence`.

If the project has no logs, metrics or traces that you can query for that environment, report `"telemetry": "missing"`. Do not look for another way to get at the data.

Write the result to `.tamma/report.json` as JSON and nothing else:
```json
{
  "telemetry": "available",
  "evidence": "the redacted log lines, trace spans and metric values that bear on the symptom",
  "missingSignal": "the fields, spans or metrics that would have shown the cause, without values (empty when nothing is missing)",
  "attached": false
}
```
Field rules:
- `telemetry` is `available`, `missing` or `unredacted`.
- `evidence` is not empty when `telemetry` is `available`. Include only what you read from the environment.
- `attached` is `true` only if you attached a debugger.
