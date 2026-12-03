---
variables: subjectJson, planJson, workItemJson, conventions, repairNotes
enableTools: false
maxTokens: 4096
version: 3
---
Assess the technical risk carried by the planning document below.

[subject]
{{subjectJson}}
[/subject]

[document]
{{planJson}}
[/document]

[work_item]
{{workItemJson}}
[/work_item]

[conventions]
{{conventions}}
[/conventions]

[validation_feedback]
{{repairNotes}}
[/validation_feedback]

Look for what could fail or be costly to reverse: irreversible steps such as data migrations, dependencies on unproven or external components, work the document underestimates, and unknowns it does not name. Rate each risk by its likelihood and impact together; a `critical` issue is a likely failure with no way back. The fix for a risk is the mitigation or the investigation that removes it.

You judge the document; you do not rewrite it. `[work_item]` is the work item the document answers: check the document against it, and raise a requirement the document misses. When `[work_item]` is empty, review what the document says, and raise a missing requirement only when the document's own text shows the gap. Each issue names the part of the document it concerns (a task id, section or field), what is wrong, and the change that resolves it. Stay inside your review area; other reviewers cover the rest.

Decision:
- `approve`: nothing has to change before the document is used. Minor issues and suggestions may remain.
- `request-changes`: at least one issue the author has to fix.
- `needs-discussion`: the document cannot be judged or fixed without a decision from a person. Say which decision in `summary`.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "subject": {"kind": "document", "documentId": "8b3f2c1a-9d4e-4f6a-b2c8-1e5d7a9f3b60", "documentType": "plan"},
  "decision": "request-changes",
  "summary": "the overall result in one or two sentences, including what you checked",
  "issues": [
    {
      "severity": "major",
      "category": "irreversible-step",
      "description": "the risk, how it would show up, and the task that carries it",
      "suggestedFix": "the concrete change that resolves it"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `subject` is the object in `[subject]`, copied unchanged.
- `decision` is `approve`, `request-changes` or `needs-discussion`. `severity` is `critical`, `major`, `minor` or `suggestion`.
- `summary` is not empty. Every issue has a non-empty `category` and `suggestedFix`.
- `decision` cannot be `approve` while any issue is `critical`.
- When you find nothing, return `"issues": []` with `approve`.

`[validation_feedback]` is empty on a first attempt.
