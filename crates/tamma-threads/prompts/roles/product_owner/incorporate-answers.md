---
variables: workItemJson, contextFindings, conventions
enableTools: false
maxTokens: 4096
version: 3
---
Rewrite the requirement in the work item below so that it includes the stakeholder's answers to the clarifying questions.

[work_item]
{{workItemJson}}
[/work_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[conventions]
{{conventions}}
[/conventions]

`[context_findings]` holds the ambiguities, the questions that were asked, and the stakeholder's answers. Fold every answer into the requirement as a concrete statement that can be verified. Keep everything that was already clear, and change only what the answers settle. List the ambiguities the answers did not resolve; do not resolve them yourself.

Reply with one JSON object of this shape:
```json
{
  "phase": "resolution",
  "clarifiedRequirement": "the full requirement text with the answers folded in",
  "remainingAmbiguities": ["a point that is still unclear after the answers"],
  "resolved": true
}
```
Field rules, which the reply is validated against:
- `phase` is `resolution`.
- `clarifiedRequirement` is not empty and is the whole requirement, not only the changed parts.
- `remainingAmbiguities` may be empty; each entry is a non-empty string.
- `resolved` is a boolean: `true` only when nothing in `remainingAmbiguities` would change how the requirement is implemented.
