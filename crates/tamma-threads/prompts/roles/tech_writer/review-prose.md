---
variables: subjectJson, planJson, workItemJson, conventions, repairNotes
enableTools: false
maxTokens: 4096
version: 1
---
Review the prose document below for whether its readers can rely on it and act on it.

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

The document is prose for people: for example a decision record, a status report, a retrospective, a postmortem, release notes or a runbook. Check that it is accurate to the sources it cites or quotes, that it is complete for the audience it names (or, when it names none, for an engineer on the team), that each step or claim is clear enough to act on, and that it follows the conventions for structure and terms. A claim the document makes without a source, where a reader would act on it, is an issue.

You judge the document; you do not rewrite it. `[work_item]` is the work item the document answers: check the document against it, and raise what it asks for that the document misses. When `[work_item]` is empty, review what the document says. Each issue names the section or sentence it concerns, what is wrong, and the change that resolves it. Leave out personal style preferences that the conventions do not back.

Decision:
- `approve`: nothing has to change before the document is used. Minor issues and suggestions may remain.
- `request-changes`: at least one issue the author has to fix.
- `needs-discussion`: the document cannot be judged or fixed without a decision from a person. Say which decision in `summary`.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "subject": {"kind": "document", "documentId": "8b3f2c1a-9d4e-4f6a-b2c8-1e5d7a9f3b60", "documentType": "prose"},
  "decision": "request-changes",
  "summary": "the overall result in one or two sentences, including what you checked",
  "issues": [
    {
      "severity": "major",
      "category": "accuracy",
      "description": "what is wrong, and the section or sentence it is in",
      "suggestedFix": "the concrete change that resolves it"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `subject` is the object in `[subject]`, copied unchanged.
- `decision` is `approve`, `request-changes` or `needs-discussion`. `severity` is `critical`, `major`, `minor` or `suggestion`.
- `summary` is not empty. Every issue has a non-empty `category` (`accuracy`, `completeness`, `clarity` or `convention`) and `suggestedFix`.
- `decision` cannot be `approve` while any issue is `critical`.
- When you find nothing, return `"issues": []` with `approve`.

`[validation_feedback]` is empty on a first attempt.
