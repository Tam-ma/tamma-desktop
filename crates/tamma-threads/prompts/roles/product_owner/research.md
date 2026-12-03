---
variables: workItemJson, findings, conventions
enableTools: false
maxTokens: 4096
version: 2
---
Write a research report on the work item below from the gathered context: ranked findings with confidence scores, for the engineering team.

[work_item]
{{workItemJson}}
[/work_item]

[gathered_context]
{{findings}}
[/gathered_context]

[conventions]
{{conventions}}
[/conventions]

Draw every finding and every citation from `[gathered_context]`. When the context is thin, report only what it supports and lower `overallConfidence`; say in `summary` what could not be established.

Reply with one JSON object of this shape:
```json
{
  "topic": "the question or topic investigated",
  "summary": "one to three sentences on what the research concluded",
  "findings": [
    {
      "title": "short headline for the finding",
      "summary": "what was learned and why it matters",
      "relevance": 0.0,
      "confidence": 0.0,
      "citations": ["path/to/file", "https://..."]
    }
  ],
  "overallConfidence": 0.0
}
```
Field rules, which the reply is validated against:
- `summary` is not empty.
- `findings` has at least one finding, each with a non-empty `title` or `summary`.
- `relevance`, `confidence` and `overallConfidence` are decimals from 0.0 to 1.0. `overallConfidence` is your confidence across all the findings.
- `findings` is ordered by `relevance` descending, then `confidence` descending.
- `citations` lists sources that appear in the gathered context.
