---
variables: workItemJson, findings, conventions
enableTools: false
maxTokens: 4096
version: 3
---
Break the issue below into an ordered set of smaller sub-tasks that can each be implemented and merged on their own.

[work_item]
{{workItemJson}}
[/work_item]

[gathered_context]
{{findings}}
[/gathered_context]

[conventions]
{{conventions}}
[/conventions]

Size each sub-task between 2 and 8 hours, and give each a definition of done. Together the sub-tasks deliver what the issue asks for and nothing more. Take scope and dependencies from the issue and the context; a dependency exists only when one sub-task cannot start before another is finished.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "summary": "one to three sentences on the breakdown and how it covers what the issue asks for",
  "subtasks": [
    {
      "id": "ST-1",
      "title": "short headline for the sub-task",
      "description": "what to implement in this sub-task",
      "acceptanceCriteria": "the definition of done for this sub-task",
      "estimateHours": 4,
      "complexity": "low|medium|high",
      "dependsOn": []
    },
    {
      "id": "ST-2",
      "title": "the next sub-task, built on ST-1",
      "description": "what to implement in this sub-task",
      "acceptanceCriteria": "the definition of done for this sub-task",
      "estimateHours": 4,
      "complexity": "low|medium|high",
      "dependsOn": ["ST-1"]
    }
  ]
}
```
Field rules, which the reply is validated against:
- `summary` is not empty.
- `subtasks` has at least one entry. Each has a unique, non-empty `id` and a `title` or `description`.
- `estimateHours` is a number from 2 to 8 inclusive. Split a sub-task that needs more than 8 hours, and merge one that needs less than 2 into a neighbour.
- `complexity` is `low`, `medium` or `high`.
- Every entry in `dependsOn` is the `id` of another sub-task in this reply.
- `subtasks` is ordered so that each sub-task comes after the ones it depends on.
