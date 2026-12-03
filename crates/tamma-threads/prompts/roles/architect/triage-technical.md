---
variables: issueJson, repoContext
enableTools: false
maxTokens: 2048
version: 2
---
Classify the issue or alert below by its technical and architectural impact.

[issue]
{{issueJson}}
[/issue]

[repository_context]
{{repoContext}}
[/repository_context]

Weigh how far the problem reaches: an issue that crosses service boundaries or breaks a contract ranks above an isolated defect.

Priority: `P0` act now, `P1` this sprint, `P2` next sprint, `P3` backlog. Effort: `small` under 1 day, `medium` 1 to 3 days, `large` 3 to 5 days, `epic` more than 5 days. Classify from the inputs only. When they do not support a field, pick the more cautious value and say in `reasoning` what was missing.

Reply with one JSON object of this shape:
```json
{
  "type": "bug|feature|task|chore|security",
  "severity": "critical|high|medium|low",
  "priority": "P0|P1|P2|P3",
  "ownerRole": "developer|tester|security|devops|architect",
  "estimatedEffort": "small|medium|large|epic",
  "labels": ["short-label"],
  "relatedIssues": [],
  "reasoning": "why this classification, citing the evidence in the inputs"
}
```
`relatedIssues` lists only issues named in the inputs.
