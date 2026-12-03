---
variables: workItemJson, contextFindings, acceptanceCriteriaJson, conventions
enableTools: false
maxTokens: 8192
version: 2
---
Draft the user flows for the feature in the work item below: the screens a user moves through, the states each screen can be in, and the transitions between them. The draft is reviewed before anything is built.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[acceptance_criteria]
{{acceptanceCriteriaJson}}
[/acceptance_criteria]

[conventions]
{{conventions}}
[/conventions]

Design for the task the user is trying to do, not for the data model. Give every screen its purpose and its states, including the empty, loading and error states, and name the trigger of every transition. Record the accessibility requirements each screen imposes. `[acceptance_criteria]` may be empty. Take requirements only from the work item and the acceptance criteria; put anything they leave undecided in `openQuestions`.

Reply with one JSON object of this shape:
```json
{
  "summary": "the user task this flow serves and the outline of the solution",
  "flows": [
    {
      "id": "F1",
      "name": "short flow name",
      "goal": "what the user accomplishes",
      "screens": [
        {
          "id": "S1",
          "name": "screen name",
          "purpose": "what this screen is for",
          "states": ["default", "empty", "loading", "error"],
          "accessibility": ["an accessibility requirement this screen imposes"]
        }
      ],
      "transitions": [
        {"from": "S1", "to": "S2", "trigger": "what the user or the system does"}
      ]
    }
  ],
  "openQuestions": ["a point the work item leaves undecided"]
}
```
Field rules:
- Every flow has at least one screen, and every screen has a non-empty `purpose` and `states`.
- `from` and `to` in every transition are ids of screens listed in the same flow.
- `openQuestions` is `[]` when nothing is undecided.
