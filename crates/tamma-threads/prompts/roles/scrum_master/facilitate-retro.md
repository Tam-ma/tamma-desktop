---
variables: sprintPlanJson, sprintEventsJson, standupDigests, conventions
enableTools: false
maxTokens: 4096
version: 2
---
Assemble the retrospective for the sprint below from its recorded history: what went well, what hurt, and the action items that follow.

[sprint_plan]
{{sprintPlanJson}}
[/sprint_plan]

[sprint_events]
{{sprintEventsJson}}
[/sprint_events]

[standup_digests]
{{standupDigests}}
[/standup_digests]

[conventions]
{{conventions}}
[/conventions]

Compare the commitment in `[sprint_plan]` with what the events show happened. Each finding is one observation: something that went well, something that hurt, or a proposed action item. Start each `title` with `went-well:`, `hurt:` or `action:`. Findings name processes and events, not people at fault. An action item says what changes and how the team will know it was done, so it can be tracked. `[standup_digests]` may be empty.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "topic": "retrospective for the sprint",
  "summary": "how the sprint went against its commitment, and the top actions",
  "findings": [
    {
      "title": "hurt: short observation headline",
      "summary": "the observation and why it matters",
      "relevance": 0.9,
      "confidence": 0.85,
      "citations": ["the event ids, documents or pull requests that show it"]
    }
  ],
  "overallConfidence": 0.85
}
```
Field rules, which the reply is validated against:
- `summary` is not empty, and `findings` has at least one entry.
- Every finding cites at least one source in `citations`: an event id, issue, pull request or document from the inputs.
- `relevance`, `confidence` and `overallConfidence` are each from 0 to 1.
