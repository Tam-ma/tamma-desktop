---
variables: subjectJson, planJson, workItemJson, a11yStandard, conventions, repairNotes
enableTools: false
maxTokens: 4096
version: 3
---
Audit the design document below (a UI spec or a description of a UI change) against the accessibility standard.

[subject]
{{subjectJson}}
[/subject]

[document]
{{planJson}}
[/document]

[work_item]
{{workItemJson}}
[/work_item]

[accessibility_standard]
{{a11yStandard}}
[/accessibility_standard]

[conventions]
{{conventions}}
[/conventions]

[validation_feedback]
{{repairNotes}}
[/validation_feedback]

Audit against the standard in `[accessibility_standard]`; when it is empty, use WCAG 2.2 level AA and say so in `summary`. Go through the document surface by surface: semantics and labelling, keyboard operability, focus management, contrast, and announcements of state changes. Each issue's `category` names the clause of the standard it breaks.

You judge the document; you do not rewrite it. `[work_item]` is the work item the document answers: check the document against it, and raise a requirement the document misses. When `[work_item]` is empty, review what the document says, and raise a missing requirement only when the document's own text shows the gap. Each issue names the part of the document it concerns (a task id, section or field), what is wrong, and the change that resolves it. Stay inside your review area; other reviewers cover the rest.

Decision:
- `approve`: nothing has to change before the document is used. Minor issues and suggestions may remain.
- `request-changes`: at least one issue the author has to fix.
- `needs-discussion`: the document cannot be judged or fixed without a decision from a person. Say which decision in `summary`.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "subject": {"kind": "document", "documentId": "8b3f2c1a-9d4e-4f6a-b2c8-1e5d7a9f3b60", "documentType": "design"},
  "decision": "request-changes",
  "summary": "the overall result in one or two sentences, including what you checked",
  "issues": [
    {
      "severity": "major",
      "category": "accessibility: WCAG 2.2 SC 2.4.7 Focus Visible",
      "description": "what fails, and where in the document",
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
