---
variables: workItemJson, contextFindings, conventions
enableTools: true
maxTokens: 8192
version: 3
---
Write the acceptance criteria for the work item below: the testable conditions that define when the work is done. The criteria are checked before merge and again at final acceptance. This is not a task breakdown; say when the work is done, not how to do it.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

`[context_findings]` holds the accepted clarification and findings, when they exist.

Write one criterion per condition that can be tested on its own. A person who did not write the code has to be able to check each criterion without reading the others, so a criterion that can only be judged by impression does not qualify. Cover the behaviour the work item asks for: the normal path, the error and edge conditions the context names, and whatever the clarification settled. Leave out criteria that need work this item does not include.

Use the `given-when-then` form for behaviour and the `checklist` form for an observable fact that is not a state change. Each criterion uses one form and carries the fields of that form.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "issueId": "example-org/example-repo#42",
  "criteria": [
    {
      "id": "AC-1",
      "form": "given-when-then",
      "given": "a signed-in user with a report that has 12 visible columns",
      "when": "the user exports the report as CSV",
      "then": "the downloaded file has a header row and all 12 columns in the order shown on screen",
      "verifiable": true,
      "scopeRef": "ST-1"
    },
    {
      "id": "AC-2",
      "form": "checklist",
      "statement": "the exported file is UTF-8 encoded and opens without import errors in a spreadsheet application",
      "verifiable": true
    }
  ]
}
```
Field rules, which the reply is validated against:
- `issueId` is required: the criteria define done for one issue. Use the issue identity given in the work item.
- There is at least one criterion, and each has a unique `id` (`AC-1`, `AC-2`, and so on).
- `form` is `given-when-then` or `checklist`.
- A `given-when-then` criterion has non-empty `given`, `when` and `then`. A `checklist` criterion has a non-empty `statement`.
- Every criterion carries `"verifiable": true`. That is your statement that it can be checked on its own; rewrite a criterion until that is true.
- `scopeRef` is optional. Include it only to name a planned subtask id that appears in the context; a `scopeRef` naming a subtask that is not there is rejected.
