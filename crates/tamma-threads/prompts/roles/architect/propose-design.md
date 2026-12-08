---
variables: workItemJson, contextFindings, repository, conventions
enableTools: false
maxTokens: 4096
version: 3
---
Propose a technical design for the requirement in the work item below. A person reviews and approves the proposal before any work is planned.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[repository]
{{repository}}
[/repository]

[conventions]
{{conventions}}
[/conventions]

Describe the recommended approach, give at least two alternatives that differ in a way that matters with the trade-offs of each, say which one you recommend and why, and evaluate how the design meets or trades away each constraint stated in the inputs. Take requirements and constraints only from the inputs. When the inputs leave a design question open, name it in `constraintEvaluation` instead of assuming an answer.

Reply with one JSON object of this shape:
```json
{
  "summary": "the proposed design and how it satisfies the requirement",
  "recommendation": "which alternative is recommended and why it wins the trade-offs",
  "recommendedAlternativeId": "A1",
  "constraintEvaluation": "how the design meets or trades off each stated constraint",
  "alternatives": [
    {
      "id": "A1",
      "name": "short name of the recommended alternative",
      "tradeoffs": "its costs and benefits relative to the others"
    },
    {
      "id": "A2",
      "name": "short name of the second alternative",
      "tradeoffs": "its costs and benefits relative to the others"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `summary`, `recommendation` and `constraintEvaluation` are non-empty.
- `alternatives` has at least two entries, each with a unique `id` and non-empty `name` and `tradeoffs`.
- `recommendedAlternativeId` is the `id` of one listed alternative.
