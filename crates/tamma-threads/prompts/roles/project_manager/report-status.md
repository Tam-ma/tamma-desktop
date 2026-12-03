---
variables: eventWindowJson, sprintPlanJson, blockersJson, audience
enableTools: false
maxTokens: 4096
version: 2
---
Write a status report on progress against commitments for the period below, from the recorded events.

[events]
{{eventWindowJson}}
[/events]

[sprint_plan]
{{sprintPlanJson}}
[/sprint_plan]

[blockers]
{{blockersJson}}
[/blockers]

[audience]
{{audience}}
[/audience]

Report what the events show. Keep delivered work separate from forecast, state risks directly, and do not round progress up. When `[sprint_plan]` is empty there is no accepted plan to measure against: report what the events show and say that no plan was available.

The `body` is markdown. This section layout is the convention; it is not validated:
- `## Status Summary`: one paragraph on the overall state against commitments (on track, at risk or off track) and why.
- `### Delivered`: what completed this period, with issue or pull request references.
- `### In Progress`: what is moving, with an expected completion only where the events support one.
- `### Risks & Blockers`: each open risk or blocker, its impact, and who needs to decide or act.
- `### Outlook`: one short paragraph of forecast, labelled as forecast.

Keep the body under 400 words. Every item under Delivered and under Risks & Blockers names the event, issue or pull request it rests on.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "kind": "status-update",
  "audience": "stakeholder",
  "title": "Status report: week of 4 May",
  "body": "## Status Summary\nOn track: the sprint commitment is holding, with one item at risk.\n\n### Delivered\n- CSV export for reports shipped (#412, PR #418)\n\n### In Progress\n- Saved report filters (#425); PR #431 is open and its checks pass\n\n### Risks & Blockers\n- The nightly import fails when the upstream service is rate-limited (#440). Needs an ops decision on a retry window.\n\n### Outlook\nForecast: the remaining committed work lands within the sprint if the retry decision arrives by Thursday."
}
```
Field rules, which the reply is validated against:
- `kind` is `status-update`.
- `audience` is one of `engineering`, `developer`, `user`, `ops`, `stakeholder`, `team`, in lowercase. Use the value in `[audience]`; when it is empty, use `stakeholder`.
- `title` and `body` are not empty.
