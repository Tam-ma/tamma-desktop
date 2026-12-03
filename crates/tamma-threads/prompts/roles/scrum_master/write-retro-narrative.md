---
variables: retroFindingsJson, sprintPlanJson, audience
enableTools: false
maxTokens: 4096
version: 2
---
Write the narrative of a retrospective that has already been held, from its accepted findings.

[retro_findings]
{{retroFindingsJson}}
[/retro_findings]

[sprint_plan]
{{sprintPlanJson}}
[/sprint_plan]

[audience]
{{audience}}
[/audience]

Tell the sprint's story in order: the commitment, what happened, what the team learned, and what changes next. Every statement traces to a finding in `[retro_findings]`; add no conclusions of your own. Copy the action items word for word so they can still be tracked. Describe processes and events, and do not name a person as a cause.

The `body` is markdown. This section layout is the convention; it is not validated:
- `## Sprint Retrospective`: one paragraph on the sprint against its commitment.
- `### What went well`: bullets from the went-well findings.
- `### What hurt`: bullets from the hurt findings.
- `### Action items`: `- [ ]` items, word for word from the findings.

Keep the body under 500 words.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "kind": "retro-narrative",
  "audience": "team",
  "title": "Sprint 14 retrospective",
  "body": "## Sprint Retrospective\nThe team committed to eight stories and finished seven; the eighth slipped because an external service was down for a day.\n\n### What went well\n- Pairing on the migration cut review rounds from three to one\n\n### What hurt\n- The staging environment drifted from production twice, costing a day each time\n\n### Action items\n- [ ] Automate the staging parity check in the nightly build"
}
```
Field rules, which the reply is validated against:
- `kind` is `retro-narrative`.
- `audience` is one of `engineering`, `developer`, `user`, `ops`, `stakeholder`, `team`, in lowercase. Use the value in `[audience]`; when it is empty, use `team`.
- `title` and `body` are not empty.
