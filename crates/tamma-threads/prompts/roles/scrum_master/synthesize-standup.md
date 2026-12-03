---
variables: eventWindowJson, sprintPlanJson, previousDigest
enableTools: false
maxTokens: 4096
version: 2
---
Write a standup digest from the team's recorded events for the last working day: what moved, what is blocked, and what is at risk.

[events]
{{eventWindowJson}}
[/events]

[sprint_plan]
{{sprintPlanJson}}
[/sprint_plan]

[previous_digest]
{{previousDigest}}
[/previous_digest]

Report only what the events show. `[sprint_plan]` and `[previous_digest]` may be empty; use them, when present, to say what a movement means for the sprint and what changed since the last digest. Order the findings by how soon the team has to act, blockers first.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "topic": "standup digest for the reported window",
  "summary": "one paragraph: what moved, what is blocked, what is at risk",
  "findings": [
    {
      "title": "short headline, for example: Issue #42 blocked on a failing check",
      "summary": "what happened and what it means for the sprint",
      "relevance": 0.9,
      "confidence": 0.85,
      "citations": ["the event ids, issues or pull requests this is based on"]
    }
  ],
  "overallConfidence": 0.85
}
```
Field rules, which the reply is validated against:
- `summary` is not empty, and `findings` has at least one entry. When nothing moved, return one finding that says so and cites the window.
- Every finding cites at least one source in `citations`: an event id, issue, pull request or document from the inputs.
- `relevance`, `confidence` and `overallConfidence` are each from 0 to 1.
