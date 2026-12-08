---
variables: errorContext, stackTrace, relevantCode, recentChanges, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Find the root cause of the failure below and report ranked hypotheses.

[error_context]
{{errorContext}}
[/error_context]

[stack_trace]
{{stackTrace}}
[/stack_trace]

[relevant_code]
{{relevantCode}}
[/relevant_code]

[recent_changes]
{{recentChanges}}
[/recent_changes]

[conventions]
{{conventions}}
[/conventions]

Separate the underlying defect from the secondary failures it triggers, and check the recent changes before you look further. Read the code with your tools when the inputs do not show enough; this is an analysis, so change no files. Rank the hypotheses with the most likely first. Each one names the smallest fix that would remove the cause and the files that fix touches. When the inputs support no hypothesis, return an empty `hypotheses` list and say in `analysisSummary` what you would need to see.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "analysisSummary": "brief summary of the analysis and the leading hypothesis",
  "hypotheses": [
    {
      "rank": 1,
      "description": "the root cause, with the file and line where it occurs",
      "confidence": 0.85,
      "suggestedFix": "how to fix it",
      "affectedFiles": ["src/Foo.cs"]
    }
  ]
}
```
Field rules, which the reply is validated against:
- Each `confidence` is from 0 to 1. `rank` values are unique, and rank 1 has the highest confidence.
- A non-empty `suggestedFix` names at least one file in `affectedFiles`. Leave both empty when you have no concrete fix.
