---
variables: workItemJson, planJson, conventions
enableTools: true
maxTokens: 16384
version: 2
---
Plan production logging, tracing and metrics for this project. This step plans only: change no application code, infrastructure or hosting.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

`[plan]` says what the plan has to cover (`cover`), how to choose the backend (`decide`), and what a log may carry (`dataRules`).

1. Read the code, the deploy configuration and the docs first. Choose the backend from what the project, its host and its environments already use. If they use none, choose the simplest fit for the host and say why. Do not assume a particular product.
2. Plan redaction in two places: at the source (the logger configuration) and in the pipeline. Logs carry no secrets, tokens, passwords, keys, connection strings, user data, or request and response bodies.
3. Plan retention for each environment, alerts on errors, latency and saturation, and one dashboard per service. Estimate the running cost and say what the estimate rests on.
4. Write the plan as a document where the project keeps its docs. That document is the only file you add or change. Do not commit or push; the runner does that.

Then write `.tamma/report.json` as one JSON object and nothing else:
```json
{
  "backend": "the log, trace and metric backend you chose",
  "summary": "the plan in a few sentences: redaction, retention, alerts, dashboards",
  "cost": "the expected running cost and what the estimate rests on",
  "planPath": "path/of/the/plan/document"
}
```
Field rules, which the report is read against:
- `backend` and `summary` are not empty. A report without either is unreadable.
- `summary` stays under 4,000 characters; the full plan is in the document.
- `planPath` is the document's path from the repository root.
- When you cannot estimate the cost, say in `cost` what is unknown instead of giving a number.

If the repository does not show where or how the project runs, so that no backend can be chosen, write no report and say what is missing.
