---
variables: workItemJson, contextFindings, conventions
enableTools: false
maxTokens: 2048
version: 2
---
Score how ambiguous or underspecified the requirement in the work item below is. The team uses the score to decide whether to ask clarifying questions before work starts.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

The score runs from 0.0 (clear and fully specified) to 1.0 (cannot be implemented as written). List each ambiguity you find in the requirement, judged against the context. Report only ambiguities the text shows: a clear requirement scores near 0 with an empty `ambiguities` list.

Ambiguity types: `vague` (a term or condition with no measurable meaning), `missing` (information the implementer needs that is not given), `contradictory` (two statements that cannot both hold), `implicit` (an assumption the text relies on without stating it).

Reply with one JSON object of this shape:
```json
{
  "score": 0.0,
  "confidence": 0.0,
  "rationale": "one to three sentences explaining the score",
  "ambiguities": [
    {
      "type": "vague|missing|contradictory|implicit",
      "description": "what is unclear, missing, contradictory or assumed, quoting the text it concerns",
      "severity": "low|medium|high",
      "recommendation": "the question to ask or the decision to make that resolves it"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `score` and `confidence` are decimals from 0.0 to 1.0. `confidence` is how sure you are of the score.
- `rationale` is not empty.
- `ambiguities` may be empty. Each entry has a non-empty `description` and a `type` from the four above.
