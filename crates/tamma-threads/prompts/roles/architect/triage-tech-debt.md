---
variables: debtItemJson, contextFindings, repository
enableTools: false
maxTokens: 2048
version: 2
---
Draft a triage decision for the technical-debt or standing-risk item below, which a scheduled scan of the codebase reported. Reviewers check the draft before it is accepted.

[debt_item]
{{debtItemJson}}
[/debt_item]

[context_findings]
{{contextFindings}}
[/context_findings]

[repository]
{{repository}}
[/repository]

Weigh how far the damage would reach and how fast the debt grows: debt that compounds, or that sits under frequently executed code, ranks above debt that is only untidy. Classify from the inputs. When they do not support a field, choose the more cautious value and say in `reasoning` what was missing.

Reply with one JSON object of this shape:
```json
{
  "kind": "ui-bug | backend-bug | security-bug | feature | docs | design | test | investigation | chore | question",
  "priority": "p0 | p1 | p2 | p3",
  "complexity": "trivial | simple | medium | complex | epic",
  "automation": "auto | assist | needs-human",
  "split": false,
  "splitReason": "why the item should become several issues (required when split is true)",
  "reasoning": "why this classification: reach, growth rate, and the evidence for both",
  "labels": ["tech-debt"],
  "comment": "optional note for the people who read the decision"
}
```
Field rules, which the reply is validated against:
- `kind`, `priority`, `complexity` and `automation` are each one value from the sets shown. `p0` is the most urgent.
- `reasoning` is not empty.
- `automation`: `auto` when the work is safe to do end to end without a person; `assist` when it can be done but a person should steer; `needs-human` when a person has to decide.
- `split` is `true` only when the work has two or more parts that can each be built and reviewed on their own, and always when `complexity` is `epic`. `splitReason` is required when `split` is `true`.
- `needs-human` applies when fixing the debt requires an architectural decision.
