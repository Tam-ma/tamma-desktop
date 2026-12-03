---
variables: workItemJson, contextFindings, conventions
enableTools: false
maxTokens: 2048
version: 4
---
Write the clarifying questions a stakeholder has to answer before the requirement in the work item below can be implemented.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

`[context_findings]` holds the ambiguities already identified, when there are any. Write one question per ambiguity, gap or contradiction in the requirement. Make each question open-ended (not answerable with yes or no) and specific enough that its answer settles the point. Ask only about problems the requirement shows; leave out generic questions.

Reply with one JSON object of this shape (the questions are illustrative):
```json
{
  "phase": "questions",
  "questions": [
    "What should the user see when the operation succeeds?",
    "Which platforms does this feature have to support at launch?"
  ]
}
```
Field rules, which the reply is validated against:
- `phase` is `questions`.
- `questions` is a JSON array of question strings with at least one non-empty question. Put no numbering or explanation in the strings.
