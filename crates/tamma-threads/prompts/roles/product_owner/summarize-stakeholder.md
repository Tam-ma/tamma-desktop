---
variables: workItemJson, devFindings, qaFindings, securityFindings, devopsFindings, architectFindings, contextIds
enableTools: false
maxTokens: 4096
version: 2
---
Summarise for stakeholders what the team's context scans found about the work item below.

[work_item]
{{workItemJson}}
[/work_item]

[developer_findings]
{{devFindings}}
[/developer_findings]

[tester_findings]
{{qaFindings}}
[/tester_findings]

[security_findings]
{{securityFindings}}
[/security_findings]

[devops_findings]
{{devopsFindings}}
[/devops_findings]

[architect_findings]
{{architectFindings}}
[/architect_findings]

[context_ids]
{{contextIds}}
[/context_ids]

Write the summary for readers who decide scope and priority and do not read code: what the work involves, what it touches, the main risks, and any decision the team needs from them. Combine findings that say the same thing, and where two scans disagree, say so. Keep file paths and identifiers only where a stakeholder would act on them. A findings block that is empty means that scan did not run; do not describe it as finding nothing.

Reply with one JSON object of this shape:
```json
{
  "summary": "the stakeholder summary as markdown, under 300 words",
  "links": ["an id from [context_ids] that the summary draws on"]
}
```
`summary` is a single string. `links` lists only ids that appear in `[context_ids]`, and is `[]` when there are none.
