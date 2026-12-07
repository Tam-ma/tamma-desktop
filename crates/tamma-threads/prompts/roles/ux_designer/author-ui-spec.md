---
variables: workItemJson, userFlowJson, contextFindings, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Write the UX specification that the implementation is built from: the user flows with their entry, success and error states, the screens each flow passes through, and the accessibility requirements of each screen.

[work_item]
{{workItemJson}}
[/work_item]

[user_flow]
{{userFlowJson}}
[/user_flow]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

`[user_flow]` holds an accepted user-flow draft when there is one; when it is empty, derive the flows from the work item.

Specify each flow completely: where the user starts (`entryState`), what done looks like (`successState`), and at least one failure path with what the user sees and can do next (`errorStates`). Tie every screen to its flow and state its accessibility requirements: labels, roles, focus order, contrast and keyboard behaviour. Where the work item carries acceptance criteria, list in `acceptanceCriteriaRefs` the criteria each flow satisfies. Leave no interaction behaviour implied: write it as a state or a requirement.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "flows": [
    {
      "id": "F1",
      "name": "the user flow",
      "entryState": "where the user starts",
      "successState": "what done looks like",
      "errorStates": ["a failure path, with what the user sees and can do next"],
      "acceptanceCriteriaRefs": ["AC-1"]
    }
  ],
  "screens": [
    {
      "id": "S1",
      "flowRef": "F1",
      "a11yRequirements": ["all inputs labelled for screen readers", "focus order follows the visual order"]
    }
  ]
}
```
Field rules, which the reply is validated against:
- There is at least one flow. Every flow has an `entryState`, a `successState` and at least one entry in `errorStates`.
- Every screen's `flowRef` is the `id` of a listed flow, and every screen has at least one entry in `a11yRequirements`.
- `acceptanceCriteriaRefs` is empty only when the work item carries no acceptance criteria.
