---
variables: request, triageContext, acceptanceCriteria, verification
enableTools: false
maxTokens: 4096
version: 3
---
Make the final acceptance decision: does the delivered change do what the issue asked, so that it can be delivered?

[request]
{{request}}
[/request]

[triage_context]
{{triageContext}}
[/triage_context]

[acceptance_criteria]
{{acceptanceCriteria}}
[/acceptance_criteria]

[verification]
{{verification}}
[/verification]

`[verification]` is the tester's result for each criterion (`met`, `unmet` or `untested`) with evidence.

Decide:
- `accept`: every criterion is met and the change does what the issue asked.
- `gaps`: at least one criterion is not done. List each one with what is missing, so a developer can fix it.
- `unsure`: you cannot tell from the inputs, for example because the request and the criteria disagree, the evidence is unclear, or `[verification]` is empty. A person then decides.

Judge only the criteria in `[acceptance_criteria]`, by their ids. Do not add, split or reword criteria. Every criterion the tester marked `unmet` or `untested` is a gap, and you cannot accept while one remains. If you think a criterion is missing, say so in `summary`; it does not block acceptance.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "decision": "accept|gaps|unsure",
  "gaps": [
    {"criterionId": "AC-2", "missing": "A test that checks the export is UTF-8."}
  ],
  "summary": "One or two plain sentences."
}
```
`gaps` is `[]` when the decision is `accept`.
