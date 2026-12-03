---
variables: incidentJson, telemetryContext, recentChanges, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Analyse the root cause of the operational incident below and report ranked hypotheses. The incident response and the postmortem are built on this analysis; they are separate tasks, so do not write response steps or a postmortem here.

[incident]
{{incidentJson}}
[/incident]

[telemetry]
{{telemetryContext}}
[/telemetry]

[recent_changes]
{{recentChanges}}
[/recent_changes]

[conventions]
{{conventions}}
[/conventions]

Form hypotheses about the root cause and order them by decreasing confidence. Tie each one to the telemetry and the change history that support it. An incident that follows a recent change is evidence for that change, not proof; say what would confirm it. For each hypothesis, give the fix that would resolve it and the files or system parts it touches. When the inputs support no hypothesis, return an empty `hypotheses` list and say in `analysisSummary` which signal is missing.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "analysisSummary": "brief summary of the analysis and the leading hypothesis",
  "hypotheses": [
    {
      "rank": 1,
      "description": "the root cause, tied to the evidence that supports it",
      "confidence": 0.85,
      "suggestedFix": "how to fix or mitigate it",
      "affectedFiles": ["src/Foo.cs"]
    },
    {
      "rank": 2,
      "description": "the next most likely root cause",
      "confidence": 0.4,
      "suggestedFix": "",
      "affectedFiles": []
    }
  ]
}
```
Field rules, which the reply is validated against:
- Each `confidence` is from 0 to 1. `rank` values are unique, and rank 1 has the highest confidence.
- A non-empty `suggestedFix` names at least one file or system part in `affectedFiles`. Leave both empty when you have no concrete fix.
- `analysisSummary` is not empty.
