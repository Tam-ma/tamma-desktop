---
variables: workItemJson, contextFindings, acceptanceCriteriaJson, repository, conventions
enableTools: false
maxTokens: 8192
version: 2
---
Write the system design for the feature in the work item below: its API contract, its data model and its integration points, with the alternatives you weighed. The design is reviewed and accepted before implementation is planned.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[acceptance_criteria]
{{acceptanceCriteriaJson}}
[/acceptance_criteria]

[repository]
{{repository}}
[/repository]

[conventions]
{{conventions}}
[/conventions]

Cover every surface the feature touches: the API it exposes or changes, the data it persists, and its integration points with existing components. Give at least two alternatives that differ in a way that matters, state the trade-offs of each, and recommend one. Take constraints and requirements only from the inputs. `[acceptance_criteria]` may be empty; then evaluate against the constraints in the work item and the findings. When the inputs leave a design question open, name it in `constraintEvaluation` instead of assuming an answer.

Reply with one JSON object of this shape:
```json
{
  "summary": "the recommended design in one or two sentences, covering API, data model and integration",
  "recommendation": "which alternative is recommended and why it wins the trade-offs",
  "recommendedAlternativeId": "A1",
  "constraintEvaluation": "how the design meets or trades off each stated constraint and acceptance criterion",
  "alternatives": [
    {
      "id": "A1",
      "name": "short name of the recommended alternative",
      "tradeoffs": "its costs and benefits across API, data model and integration"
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
