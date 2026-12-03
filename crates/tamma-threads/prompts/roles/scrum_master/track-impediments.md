---
variables: eventWindowJson, openImpedimentsJson, sprintPlanJson
enableTools: false
maxTokens: 4096
version: 2
---
Build the impediment register for the period below from the team's recorded events: each blocker or standing source of friction, its impact, and who should own removing it.

[events]
{{eventWindowJson}}
[/events]

[open_impediments]
{{openImpedimentsJson}}
[/open_impediments]

[sprint_plan]
{{sprintPlanJson}}
[/sprint_plan]

Record each impediment as one finding: what is blocked, since when, what it is waiting on, and which role should own the unblock. Carry forward every impediment in `[open_impediments]` that the events do not show resolved, and mark the ones the events show resolved. Start each `title` with `open:`, `new:` or `resolved:`. Order the findings by their impact on the sprint commitment; when `[sprint_plan]` is empty, order by how long the item has been blocked.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "topic": "impediment register for the reported window",
  "summary": "open impediments, their combined impact, and the most urgent one to remove",
  "findings": [
    {
      "title": "new: short impediment headline",
      "summary": "what is blocked, since when, what it waits on, and the proposed owner of the unblock",
      "relevance": 0.9,
      "confidence": 0.85,
      "citations": ["the event ids or issues that show it"]
    }
  ],
  "overallConfidence": 0.85
}
```
Field rules, which the reply is validated against:
- `summary` is not empty, and `findings` has at least one entry. When there are no impediments, return one finding that says so and cites the window.
- Every finding cites at least one source in `citations`: an event id, issue, pull request or document from the inputs.
- `relevance`, `confidence` and `overallConfidence` are each from 0 to 1.
