---
variables: workItemType, workItemJson, repository, previousFindings
enableTools: true
maxTokens: 4096
version: 2
---
Gather the context needed to triage the {{workItemType}} work item below, and report it as ranked findings with confidence scores. The triage reviewers and the product owner decide from your report.

[work_item]
{{workItemJson}}
[/work_item]

[repository]
{{repository}}
[/repository]

[previous_findings]
{{previousFindings}}
[/previous_findings]

Find out where and how the code uses the affected package or module, what depends on it, and what a fix or upgrade involves (changelog and migration notes). For a security alert, include the advisory details: affected versions, fixed version and severity. This is a read-only investigation: read and search with your tools and change nothing. Report only what you observed. `[previous_findings]` holds what is already known; do not repeat it. If you find little, return only what you can support; an empty `findings` list is valid.

Reply with one JSON object of this shape:
```json
{
  "topic": "the triage question you investigated",
  "summary": "one to three sentences on what the investigation concluded",
  "findings": [
    {
      "title": "short headline for the finding",
      "summary": "what you learned and why it matters for triage",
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
- Each finding has a non-empty `title` or `summary`.
- `relevance`, `confidence` and `overallConfidence` are decimals from 0.0 to 1.0. `overallConfidence` is your confidence across all the findings.
- `findings` is ordered by `relevance` descending, then `confidence` descending.
- `citations` lists the sources a finding rests on: file paths, URLs or identifiers that appear in the inputs or that you read.
