---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Rebuild the path of a production failure from redacted telemetry, so that the failure can be reproduced locally without production data. This is a read-only task: change no file in the repository.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` holds the symptom and the redacted evidence. From that evidence and the code and schema in this checkout, work out:
- the request sequence that leads to the failure;
- the code path it takes;
- the shape of the data involved: types, nulls, sizes and counts.

Copy no value from the evidence: no user data, secrets, tokens, or request and response bodies. Describe a value by its shape (type, length, null or not, count), and keep the redaction markers the source left. If something in the evidence looks like real user data or a secret, stop: set `enoughSignal` to `false` and say in `missingSignal` that the evidence was not fully redacted, without quoting it.

If the evidence is not enough to rebuild the path, set `enoughSignal` to `false` and name in `missingSignal` the fields, spans or metrics that would have shown the cause. Do not fill a gap in the path with a guess.

Write the result to `.tamma/report.json` as JSON and nothing else:
```json
{
  "enoughSignal": true,
  "path": "the code path, with files and functions",
  "requestSequence": "the requests in order",
  "dataShape": "types, nulls, sizes and counts",
  "missingSignal": "what would have shown the cause (empty when the evidence was enough)"
}
```
`enoughSignal` is a boolean. The report is unreadable without it.
